// SPDX-License-Identifier: AGPL-3.0-or-later

//! File handling for the GUI shell: Open / Save / Save As / Export (SVG, PDF, DXF via the pre-export panel), the
//! unsaved-changes guard and recent files (SPEC §10, M1 #74).
//!
//! The document is only ever replaced through [`AppState::load`], which starts
//! a fresh command history (SPEC §11). Error messages shown to the user never
//! contain file names or document contents, and nothing here logs either
//! (CLAUDE.md, Secure Coding).

mod background;
mod deferred;
mod open;
mod profiles;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod recovery;
#[cfg(not(target_arch = "wasm32"))]
pub use recovery::FLAG as RECOVER_FLAG;
mod shown;
mod wait;
#[cfg(target_arch = "wasm32")]
mod web;
pub(crate) mod work;

use crate::settings::Settings;
use crate::state::AppState;
use crate::views::canvas::{LEAVE_OUT, LEAVE_OUT_TIP};
use locus_doc::{Document, EntityId, OperationKind};
use locus_export::MachineProfile;
use locus_export::{Prepared, Severity};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;

/// Which files an Insert / Import reference picker offers (#386):
/// INSERT ▸ Insert SVG… and Insert DXF… each pick one format, File ▸
/// Import reference… either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insert {
    Svg,
    Dxf,
    /// An image to trace over (#390): PNG or JPEG, or BMP, TIFF, WebP or GIF as PNG (#630),
    /// or an SVG drawn as a picture (#673).
    Image,
    Any,
}

impl Insert {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn label(self) -> &'static str {
        match self {
            Insert::Svg => "SVG",
            Insert::Dxf => "DXF",
            Insert::Image => "PNG, JPEG, BMP, TIFF, WebP, GIF or SVG",
            Insert::Any => "SVG, DXF or an image",
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn extensions(self) -> &'static [&'static str] {
        match self {
            Insert::Svg => &["svg"],
            Insert::Dxf => &["dxf"],
            // BMP, TIFF, WebP and GIF are converted to PNG (#630); an SVG
            // is drawn as one (#673).
            Insert::Image => &[
                "png", "jpg", "jpeg", "bmp", "dib", "tif", "tiff", "webp", "gif", "svg",
            ],
            Insert::Any => &[
                "svg", "dxf", "png", "jpg", "jpeg", "bmp", "dib", "tif", "tiff", "webp", "gif",
            ],
        }
    }

    /// The browser file input's `accept`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    fn accept(self) -> &'static str {
        match self {
            Insert::Svg => ".svg",
            Insert::Dxf => ".dxf",
            Insert::Image => ".png,.jpg,.jpeg,.bmp,.dib,.tif,.tiff,.webp,.gif,.svg",
            Insert::Any => ".svg,.dxf,.png,.jpg,.jpeg,.bmp,.dib,.tif,.tiff,.webp,.gif",
        }
    }
}

/// One finding from an extra pre-export check: a validator plugin (#234).
#[derive(Debug, Clone, PartialEq)]
pub struct ExtraFinding {
    pub error: bool,
    pub message: String,
    pub entities: Vec<EntityId>,
}

/// Extra pre-export checks, run after the built-in §8 ones and shown next to
/// them. They can't hide the built-in findings: those are computed first and
/// separately.
#[derive(Clone)]
pub struct ExtraChecks(pub std::sync::Arc<CheckFn>);

/// One extra check: export model in, findings out.
pub type CheckFn = dyn Fn(&locus_export::ExportModel) -> Vec<ExtraFinding> + Send + Sync;

impl std::fmt::Debug for ExtraChecks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExtraChecks")
    }
}

/// Hands the browser a file to download (web build).
#[cfg(target_arch = "wasm32")]
pub fn download_file(name: &str, data: &[u8], mime: &str) {
    web::Web::download(name, data, mime);
}

#[cfg(any(target_arch = "wasm32", test))]
pub(crate) use deferred::Format as DeferredFormat;

const RECENT_KEY: &str = "recent_files";
const MAX_RECENT: usize = 10;

/// Something that replaces the open document, so it needs the
/// unsaved-changes guard first.
/// An answered "Unsaved changes" question, done two frames later (#957). A
/// file window holds up the frame that opens it, so one opened from the
/// frame that drew the question leaves the question painted behind it, and
/// still there after a file is chosen, as if it were being asked again.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct Answered {
    action: Action,
    /// The drawing as it was when the answer was given.
    held: Box<Document>,
    /// A frame without the question has been drawn.
    cleared: bool,
}

#[derive(Debug)]
enum Action {
    New,
    OpenDialog,
    #[cfg(not(target_arch = "wasm32"))]
    Open(PathBuf),
    /// A built-in sample.
    Replace(Box<Document>),
    /// Close the window (desktop only; the browser tab has no close request).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Quit,
}

/// What an export made with no window left out (#889), for the status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeftOut {
    /// The line shown: it has to fit the status bar.
    pub(crate) short: String,
    /// The layer it names, which may be shortened to make it fit.
    pub(crate) name: Option<String>,
    /// Every layer, with its areas and what to do: the hover text and what a
    /// screen reader reads.
    pub(crate) full: String,
}

/// The unsaved work window's width, and the room its buttons take.
#[cfg(not(target_arch = "wasm32"))]
const OFFER_WIDTH: f32 = 420.0;
#[cfg(not(target_arch = "wasm32"))]
const ROW_BUTTONS: f32 = 140.0;

/// What was asked for on one row.
#[cfg(not(target_arch = "wasm32"))]
enum Row {
    Open,
    Ask,
    Delete,
    Keep,
}

/// One kept drawing in its frame: name and age, then Discard and Open, or
/// the question about deleting it, with the keyboard on "Keep it".
#[cfg(not(target_arch = "wasm32"))]
fn offer_row(
    ui: &mut egui::Ui,
    left: &recovery::Leftover,
    now: u64,
    asked: bool,
    focus: bool,
) -> Option<Row> {
    let name = left.about.name.as_deref().unwrap_or("Never saved");
    let mut answer = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let width = (ui.available_width() - ROW_BUTTONS).max(0.0);
            ui.vertical(|ui| {
                ui.set_width(width);
                // Shortened to fit, and whole when pointed at.
                ui.add(egui::Label::new(egui::RichText::new(name).strong()).truncate());
                ui.weak(format!("Copied {}", recovery::ago(left.about.written, now)));
                if left.file_is_newer {
                    ui.label("Your saved file is newer than this copy.");
                }
                if asked {
                    ui.label("Delete this copy for good?");
                }
            });
            if asked {
                let b = ui.button("Delete");
                if crate::theme::named(b, &format!("Delete {name} for good")).clicked() {
                    answer = Some(Row::Delete);
                }
                let b = ui.button("Keep it");
                if focus {
                    b.request_focus();
                }
                if crate::theme::named(b, &format!("Keep {name}")).clicked() {
                    answer = Some(Row::Keep);
                }
            } else {
                let b = ui.button("Discard");
                if crate::theme::named(b, &format!("Discard {name}")).clicked() {
                    answer = Some(Row::Ask);
                }
                let t = crate::theme::tokens(ui);
                let text = egui::RichText::new("Open").color(t.accent_ink);
                let b = ui.add(egui::Button::new(text).fill(t.accent));
                if crate::theme::named(b, &format!("Open {name}")).clicked() {
                    answer = Some(Row::Open);
                }
            }
        });
    });
    answer
}

/// The drawing as last saved or opened, and whether the one at a revision
/// differs from it: comparing the two takes milliseconds on a large drawing,
/// and every frame asks (#732). A new one has no answer yet.
#[derive(Debug)]
struct Saved {
    doc: Document,
    answer: std::cell::Cell<Option<(u64, bool)>>,
}

impl From<Document> for Saved {
    fn from(doc: Document) -> Self {
        Self {
            doc,
            answer: Default::default(),
        }
    }
}

#[derive(Debug)]
pub struct FileIo {
    /// Where the open document was loaded from / last saved to (desktop).
    path: Option<PathBuf>,
    /// Display name of the open document (file name; no directory).
    name: Option<String>,
    /// The first frame adopts the canvas's starting document as the baseline.
    started: bool,
    /// A drawing on its way in (#1041).
    opening: Option<open::Opening>,
    /// For its worker to ask for a repaint.
    ctx: egui::Context,
    /// The document as last saved or loaded; the document is dirty when it differs.
    baseline: Saved,
    recent: Vec<PathBuf>,
    error: Option<String>,
    notice: Option<String>,
    /// What a save or export just did, for the status bar's live region:
    /// taken by the app once (#642).
    done: Option<String>,
    /// What that export left out (#889), taken with it.
    left_out: Option<LeftOut>,
    /// What File ▸ Import reference… did (#243): result and warnings.
    reference_notice: Option<String>,
    /// Said with the next reference import's result: an animated GIF or
    /// WebP keeps only its first frame (#630).
    import_note: Option<String>,
    /// The picker the reference import came from: Insert image… makes an
    /// SVG a picture, the others make it geometry (#673).
    reference_kind: Insert,
    /// A large image waiting for "Import downsampled" (#533).
    large_image: Option<LargeImage>,
    pending: Option<Action>,
    /// What the question was answered to go on with (#957).
    #[cfg(not(target_arch = "wasm32"))]
    answered: Option<Answered>,
    /// The user just asked again: bring the question to the front (#712).
    pending_front: bool,
    /// The open pre-export panel (SPEC §8 Validation, #128).
    export: Option<ExportPanel>,
    /// The user just asked for the panel: bring it to the front (#712).
    export_front: bool,
    /// File ▸ Export ▸ "Each layer as a separate file" (#291).
    export_each_layer: bool,
    /// PNG settings (#332), kept for the session.
    png: locus_export::PngOptions,
    /// Export only the selection as PNG.
    png_selection: bool,
    exporters: locus_export::Registry,
    /// The formats in `exporters` that are written after the window closes.
    deferred: deferred::Deferred,
    /// The machine profile manager (#286, design §6.4).
    profiles: profiles::Manager,
    /// The export dialog's bed view (#443).
    bed_view: crate::views::machine_panel::BedView,
    checks: Option<ExtraChecks>,
    /// Preparing and writing off the UI thread (#837).
    background: background::Background,
    allow_close: bool,
    last_title: String,
    /// A library file picked for Import library… (#571): its name and
    /// text, untrusted, for the app to read.
    library_file: Option<(String, String)>,
    /// This Locus's recovery copy (#928); `None` until the app starts it.
    #[cfg(not(target_arch = "wasm32"))]
    recorder: Option<recovery::Recorder>,
    /// Copies left by an earlier run, while they are being offered.
    #[cfg(not(target_arch = "wasm32"))]
    offered: Vec<recovery::Leftover>,
    /// The report window after a crash, or from the Help menu (#927).
    #[cfg(not(target_arch = "wasm32"))]
    report: Option<crate::report::Report>,
    #[cfg(not(target_arch = "wasm32"))]
    report_shown: crate::report::Shown,
    /// Opens the browser; a test puts its own here.
    #[cfg(not(target_arch = "wasm32"))]
    open_address: fn(&str) -> std::io::Result<()>,
    /// Where recovered work was saved, so that Save starts there. Never
    /// written to without the user choosing it in the dialog.
    #[cfg(not(target_arch = "wasm32"))]
    was_at: Option<PathBuf>,
    /// Where this run looks for left-over copies.
    #[cfg(not(target_arch = "wasm32"))]
    recovery_folder: Option<PathBuf>,
    /// How many copies could be offered, for the File menu (#946).
    #[cfg(not(target_arch = "wasm32"))]
    kept: usize,
    /// Copies given to a new window, which may not have claimed them yet.
    #[cfg(not(target_arch = "wasm32"))]
    handed: Vec<PathBuf>,
    /// The last pass the File menu was drawn in, to tell when it opens.
    #[cfg(not(target_arch = "wasm32"))]
    menu_pass: u64,
    /// The offer is new: bring it to the front.
    #[cfg(not(target_arch = "wasm32"))]
    offer_front: bool,
    /// The copy the user is being asked about deleting.
    #[cfg(not(target_arch = "wasm32"))]
    discarding: Option<PathBuf>,
    /// The question has just been asked: put the keyboard on "Keep it".
    #[cfg(not(target_arch = "wasm32"))]
    discard_focus: bool,
    /// The last copy opened from the offer, to say which.
    #[cfg(not(target_arch = "wasm32"))]
    opened: Option<String>,
    /// Starts another Locus on a copy, so as not to replace this drawing.
    #[cfg(not(target_arch = "wasm32"))]
    new_window: fn(&Path) -> std::io::Result<()>,
    #[cfg(target_arch = "wasm32")]
    web: web::Web,
}

impl FileIo {
    #[cfg(test)]
    pub(crate) fn set_error_for_test(&mut self, msg: &str) {
        self.error = Some(msg.to_owned());
    }

    #[cfg(test)]
    pub(crate) fn set_notice_for_test(&mut self, restored: bool) {
        let msg = Some("Something happened.".to_owned());
        if restored {
            self.notice = msg;
        } else {
            self.reference_notice = msg;
        }
    }

    /// The "Unsaved changes" question, as quitting asks it.
    #[cfg(test)]
    pub(crate) fn ask_unsaved_for_test(&mut self) {
        self.pending = Some(Action::Quit);
        self.pending_front = true;
    }

    /// An image picked from a file, as INSERT ▸ Image does.
    #[cfg(test)]
    pub(crate) fn image_for_test(&mut self, canvas: &mut AppState, bytes: Vec<u8>) {
        self.reference_kind = Insert::Image;
        self.take_reference(canvas, "picture.png".to_owned(), bytes);
    }

    #[cfg(test)]
    pub(crate) fn svg_for_test(&mut self, canvas: &mut AppState, bytes: Vec<u8>) {
        self.reference_kind = Insert::Svg;
        self.take_reference(canvas, "drawing.svg".to_owned(), bytes);
    }

    pub fn new(ctx: &egui::Context, storage: Option<&dyn eframe::Storage>) -> Self {
        let recent = storage
            .and_then(|s| s.get_string(RECENT_KEY))
            .and_then(|j| serde_json::from_str::<Vec<PathBuf>>(&j).ok())
            .unwrap_or_default();
        Self {
            opening: None,
            ctx: ctx.clone(),
            path: None,
            name: None,
            started: false,
            baseline: Document::new().into(),
            recent: recent.into_iter().take(MAX_RECENT).collect(),
            error: None,
            notice: None,
            done: None,
            left_out: None,
            reference_notice: None,
            import_note: None,
            reference_kind: Insert::Any,
            large_image: None,
            pending: None,
            #[cfg(not(target_arch = "wasm32"))]
            answered: None,
            pending_front: false,
            export: None,
            export_front: false,
            export_each_layer: false,
            png: locus_export::PngOptions::default(),
            png_selection: false,
            exporters: locus_export::Registry::builtin(),
            deferred: Default::default(),
            profiles: profiles::Manager::default(),
            bed_view: Default::default(),
            checks: None,
            background: background::Background::new(ctx),
            allow_close: false,
            last_title: String::new(),
            library_file: None,
            #[cfg(not(target_arch = "wasm32"))]
            recorder: None,
            #[cfg(not(target_arch = "wasm32"))]
            offered: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            recovery_folder: None,
            #[cfg(not(target_arch = "wasm32"))]
            kept: 0,
            #[cfg(not(target_arch = "wasm32"))]
            handed: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            menu_pass: 0,
            #[cfg(not(target_arch = "wasm32"))]
            report: None,
            #[cfg(not(target_arch = "wasm32"))]
            report_shown: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            open_address: crate::report::open_in_browser,
            #[cfg(not(target_arch = "wasm32"))]
            offer_front: false,
            #[cfg(not(target_arch = "wasm32"))]
            discarding: None,
            #[cfg(not(target_arch = "wasm32"))]
            discard_focus: false,
            #[cfg(not(target_arch = "wasm32"))]
            opened: None,
            #[cfg(not(target_arch = "wasm32"))]
            new_window,
            #[cfg(not(target_arch = "wasm32"))]
            was_at: None,
            #[cfg(target_arch = "wasm32")]
            web: web::Web::new(ctx),
        }
    }

    /// Replace the export formats, e.g. the built-ins plus installed
    /// exporter plugins (#184).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_exporters(&mut self, exporters: locus_export::Registry) {
        self.exporters = exporters;
    }

    /// Replace the extra pre-export checks (validator plugins, #234).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_checks(&mut self, checks: Option<ExtraChecks>) {
        self.checks = checks;
    }

    pub fn save_state(&self, storage: &mut dyn eframe::Storage) {
        if let Ok(json) = serde_json::to_string(&self.recent) {
            storage.set_string(RECENT_KEY, json);
        }
    }

    /// A request to close the window with unsaved work is turned into the
    /// "Unsaved changes" question (#819). Called from `App::logic`, which
    /// eframe runs even while the window is minimised or hidden: `App::ui`
    /// doesn't run then, and eframe closes the window unless a frame sent
    /// `CancelClose`. The window comes back to the front for the question.
    /// Reads the raw input (`i.raw`), which the logic-only path updates;
    /// the processed `i.viewport()` is still the last full pass's there.
    /// A request eframe keeps for the next pass is seen twice; that is
    /// harmless, the question is already open and nothing is closed.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn close_requested(&mut self, ctx: &egui::Context, canvas: &AppState) {
        if ctx.input(|i| i.raw.viewport().close_requested())
            && !self.allow_close
            // While a drawing opens, the one on show is already answered
            // for (#1041).
            && ((!self.is_opening() && self.dirty(canvas)) || self.profiles.unsaved())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.pending = Some(Action::Quit);
            self.pending_front = true;
        }
    }

    /// Start keeping a recovery copy in `data`, and offer what earlier runs
    /// left (#928). The app calls this once; tests of other things don't.
    #[cfg(not(target_arch = "wasm32"))]
    ///
    /// `asked` is the one copy this Locus was started to open: nothing else
    /// is offered then.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start_recovery(
        &mut self,
        ctx: &egui::Context,
        canvas: &mut AppState,
        data: &Path,
        asked: Option<PathBuf>,
    ) {
        let folder = data.join(recovery::FOLDER);
        self.recovery_folder = Some(folder.clone());
        let waker = ctx.clone();
        self.recorder = recovery::Recorder::start(folder.clone(), move || waker.request_repaint());
        match asked {
            // Only ever one of our own copies: it is deleted afterwards.
            Some(copy) if copy.parent() == Some(folder.as_path()) => {
                self.recover(canvas, recovery::leftover(copy), None);
            }
            Some(_) => {}
            None => {
                self.offered = recovery::leftovers(&folder);
                self.kept = self.offered.len();
                self.report = crate::report::Report::at_start(data, &self.offered);
                self.offer_front = !self.offered.is_empty() || self.report.is_some();
            }
        }
    }

    /// Write the recovery copy when it is due. Called from `App::logic`, so
    /// a minimised window is covered too.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn recovery_tick(&mut self, ctx: &egui::Context, canvas: &mut AppState) {
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        let now = ctx.input(|i| i.time);
        let holding = ctx.input(|i| i.pointer.any_down());
        let seen = (canvas.doc.generation, canvas.doc.scene_stamp);
        let (baseline, name) = (&self.baseline, &self.name);
        let path = self.path.as_ref().or(self.was_at.as_ref());
        let doc = canvas.document();
        let (again, said) = recorder.tick(
            now,
            seen,
            holding,
            || !doc.same_content(&baseline.doc),
            || {
                let about = recovery::About {
                    name: name.clone(),
                    path: path.cloned(),
                    written: recovery::unix_now(),
                };
                (doc.clone(), about)
            },
        );
        if let Some(again) = again {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(again));
        }
        if let Some(said) = said {
            canvas.say(said);
        }
    }

    /// Locus is closing normally: remove the copy, unless work is unsaved
    /// and nobody chose to leave it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_recovery(&mut self, canvas: &AppState) {
        let keep = !self.allow_close && !self.is_opening() && self.dirty(canvas);
        if let Some(recorder) = self.recorder.take() {
            recorder.finish(keep);
        }
    }

    /// The drawing is as saved, or its changes were discarded.
    fn recovery_clean(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(r) = self.recorder.as_mut() {
            r.clean();
        }
    }

    /// Open a left-over copy here, as unsaved work. False where another
    /// Locus has it; one that can't be read is kept, and said.
    #[cfg(not(target_arch = "wasm32"))]
    fn recover(
        &mut self,
        canvas: &mut AppState,
        left: recovery::Leftover,
        told: Option<String>,
    ) -> bool {
        if self.is_opening() {
            return false;
        }
        let Some(lock) = recovery::claim(&left.copy) else {
            self.error = Some("That copy is open in another Locus window.".to_owned());
            return false;
        };
        let copy = left.copy.clone();
        let from = open::From::Copy {
            left: Box::new(left),
            lock,
            told,
        };
        self.start_opening(canvas, from, move || read_copy(&copy));
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn recovered(
        &mut self,
        canvas: &mut AppState,
        left: recovery::Leftover,
        lock: std::fs::File,
        told: Option<String>,
        answer: Result<open::Opened, String>,
    ) {
        match answer {
            Ok(o) => {
                self.replace_made(canvas, o.sketcher, o.scene, None, left.about.name);
                self.was_at = left.about.path;
                // Unsaved: the user says where it goes. And the first frame
                // mustn't take it for what was saved.
                self.baseline = Document::new().into();
                self.started = true;
                if o.missing.any() {
                    // The copy and what is beside it stay, to be offered
                    // at the next start.
                    self.handed.push(left.copy);
                } else if let Some(r) = self.recorder.as_mut() {
                    r.retire(left.copy, lock);
                }
                self.notice = lost_note(o.missing).or(o.note);
                if told.is_some() {
                    self.opened = told;
                }
            }
            Err(msg) => {
                self.error = Some(format!(
                    "{msg} The recovery copy has been kept, and will be offered again."
                ));
            }
        }
    }

    /// "Open it" on one row. A drawing that is already here (opened from a
    /// file, or drawn) is never replaced: the copy gets a window of its own.
    #[cfg(not(target_arch = "wasm32"))]
    fn open_copy(&mut self, canvas: &mut AppState, k: usize) {
        if self.is_opening() {
            return;
        }
        let left = self.offered[k].clone();
        let name = left
            .about
            .name
            .clone()
            .unwrap_or_else(|| "the never-saved drawing".to_owned());
        if self.path.is_some() || self.name.is_some() || self.dirty(canvas) {
            if let Err(e) = (self.new_window)(&left.copy) {
                self.error = Some(format!(
                    "Could not open another window ({}). The recovery copy has been kept.",
                    e.kind()
                ));
                return;
            }
            self.handed.push(left.copy);
            self.opened = Some(format!("{name} in a new window"));
        } else {
            self.recover(canvas, left, Some(name));
        }
        self.offered.remove(k);
    }

    /// The copies to offer now: none of a running Locus's, this one's
    /// included, as each holds the lock on its own.
    #[cfg(not(target_arch = "wasm32"))]
    fn left_over(&self) -> Vec<recovery::Leftover> {
        let mut found = self
            .recovery_folder
            .as_deref()
            .map_or_else(Vec::new, recovery::leftovers);
        found.retain(|l| !self.handed.contains(&l.copy));
        found
    }

    /// File, Unsaved work (#946): the window again, as the folder is now.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn show_unsaved(&mut self, canvas: &mut AppState) {
        self.offered = self.left_over();
        self.kept = self.offered.len();
        if self.offered.is_empty() {
            canvas.say("No unsaved work to bring back.".to_owned());
            return;
        }
        self.report = None;
        self.opened = None;
        self.discarding = None;
        self.offer_front = true;
    }

    /// Open a web page of Locus's in the browser. egui's own links do nothing
    /// in the desktop build (#927).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_page(&mut self, address: &str) {
        if (self.open_address)(address).is_err() {
            self.error = Some(format!(
                "The browser couldn't be opened. The page is {address}"
            ));
        }
    }

    /// Help, Report a problem (#927).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn report_a_problem(&mut self, data: Option<PathBuf>) {
        self.report = Some(crate::report::Report::by_hand(data));
        self.report_shown = Default::default();
        self.offer_front = true;
    }

    /// The window goes once there is nothing left to open, unless the report
    /// is being looked at.
    #[cfg(not(target_arch = "wasm32"))]
    fn close_report_if_done(&mut self) {
        if self.offered.is_empty() && !self.report_shown.open {
            self.report = None;
        }
    }

    /// "Unsaved work found": each copy, to open or discard. After a crash, or
    /// from the Help menu, also the report (#927).
    #[cfg(not(target_arch = "wasm32"))]
    fn offer_dialog(&mut self, ctx: &egui::Context, canvas: &mut AppState) {
        if self.offered.is_empty() && self.report.is_none() {
            return;
        }
        let title = match &self.report {
            Some(r) if r.by_hand => "Report a problem",
            Some(r) => r.title(),
            None => "Unsaved work found",
        };
        let by_hand = self.report.as_ref().is_some_and(|r| r.by_hand);
        let close = by_hand || self.offered.is_empty() && self.opened.is_some();
        let now = recovery::unix_now();
        let (mut open, mut ask, mut delete) = (None, None, None);
        let (mut keep, mut later) = (false, false);
        let has_copies = !self.offered.is_empty();
        let asking = self.discarding.clone();
        let focus = std::mem::take(&mut self.discard_focus);
        // Only a text box drawn this frame can have had the keyboard: one
        // that went with its window mustn't hold Esc in the next (#946).
        self.report_shown.typing = false;
        crate::dialog::Dialog::new(title)
            .front(std::mem::take(&mut self.offer_front))
            .short()
            .show(ctx, |ui| {
                ui.set_width(OFFER_WIDTH);
                if has_copies {
                    ui.weak("A copy of your work was kept.");
                }
                if let Some(name) = &self.opened {
                    if self.offered.is_empty() {
                        ui.label(format!("Opened {name}."));
                    } else {
                        ui.label(format!("Opened {name}. The others are still here."));
                    }
                }
                crate::dialog::body(ui, |ui| {
                    for (k, left) in self.offered.iter().enumerate() {
                        let asked = asking.as_ref() == Some(&left.copy);
                        match offer_row(ui, left, now, asked, focus) {
                            Some(Row::Open) => open = Some(k),
                            Some(Row::Ask) => ask = Some(k),
                            Some(Row::Delete) => delete = Some(k),
                            Some(Row::Keep) => keep = true,
                            None => {}
                        }
                    }
                    if let Some(report) = self.report.as_mut() {
                        crate::report::section(
                            ui,
                            report,
                            &mut self.report_shown,
                            self.open_address,
                        );
                    }
                });
                ui.separator();
                let mut not_now = None;
                ui.horizontal(|ui| {
                    if has_copies {
                        ui.weak("Later: File > Unsaved work");
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // The safe button: nothing is opened or deleted.
                        not_now = Some(ui.button(if close { "Close" } else { "Not now" }));
                    });
                });
                let not_now = not_now.is_some_and(|not_now| {
                    if asking.is_none() {
                        crate::dialog::focus_when_opens(ui, &not_now);
                    }
                    not_now.clicked()
                });
                let kind = crate::dialog::Confirm::Destructive;
                let esc = crate::dialog::keys(ui, kind, false).is_some();
                // While the question is up, Esc answers it.
                keep |= esc && asking.is_some();
                // Esc in the text box leaves the box, not the window.
                let esc = esc && !self.report_shown.typing;
                later = not_now || (esc && asking.is_none());
            });
        if let Some(k) = ask {
            self.discarding = Some(self.offered[k].copy.clone());
            self.discard_focus = true;
            ctx.request_repaint();
        }
        if keep {
            self.discarding = None;
        }
        if let Some(k) = delete {
            self.discarding = None;
            let copy = self.offered.remove(k).copy;
            // Not one another window has opened meanwhile.
            if let Some(lock) = recovery::claim(&copy) {
                drop(lock);
                recovery::discard(&copy);
            }
            self.close_report_if_done();
            self.kept = self.offered.len();
        }
        if later {
            self.discarding = None;
            // Still on disk, and File has the way back.
            if has_copies {
                self.kept = self.offered.len();
            }
            self.offered.clear();
            self.report = None;
        }
        if let Some(k) = open {
            self.discarding = None;
            self.open_copy(canvas, k);
            self.kept = self.offered.len();
            self.close_report_if_done();
        }
    }

    fn dirty(&self, canvas: &AppState) -> bool {
        let revision = canvas.doc.sketcher.revision();
        if let Some((of, dirty)) = self.baseline.answer.get()
            && of == revision
        {
            return dirty;
        }
        let dirty = !canvas.document().same_content(&self.baseline.doc);
        self.baseline.answer.set(Some((revision, dirty)));
        dirty
    }

    /// Opens a drawing named on the command line (a file-association
    /// double-click, packaging #245). Nothing is open yet, so no guard is
    /// needed; a bad file shows the usual error dialog.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_startup_path(&mut self, canvas: &mut AppState, path: PathBuf) {
        self.open_path(canvas, path);
    }

    /// Replace the open document with a built-in sample (guarded).
    pub fn open_sample(&mut self, ctx: &egui::Context, canvas: &mut AppState, doc: Document) {
        self.request(ctx, canvas, Action::Replace(Box::new(doc)));
    }

    /// Per-frame work: shortcuts, the close guard, window title and dialogs.
    pub fn update(&mut self, ctx: &egui::Context, canvas: &mut AppState, settings: &mut Settings) {
        use egui::{Key, KeyboardShortcut, Modifiers};
        if !self.started {
            self.started = true;
            self.baseline = canvas.document().clone().into();
        }
        self.take_opened(canvas);
        // Shift+S is consumed first: egui lets Ctrl+S match Ctrl+Shift+S too.
        let (open, save_as, save) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&open_shortcut()),
                i.consume_shortcut(&KeyboardShortcut::new(
                    Modifiers::COMMAND | Modifiers::SHIFT,
                    Key::S,
                )),
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::S)),
            )
        });
        if open {
            self.request(ctx, canvas, Action::OpenDialog);
        }
        if save_as {
            self.save(canvas, true);
        } else if save {
            self.save(canvas, false);
        }

        #[cfg(target_arch = "wasm32")]
        self.web_update(ctx, canvas, settings);

        #[cfg(not(target_arch = "wasm32"))]
        {
            canvas.view.unsaved_work = self.kept;
        }

        self.sync_title(ctx, canvas);
        self.dialogs(ctx, canvas, settings);
        self.opening_sign(ctx);
    }

    /// OUTPUT ▸ Export… and Ctrl+E (#325): the export dialog with the
    /// machine-profile picker, which validates first (SPEC §8).
    pub fn open_export(&mut self, canvas: &AppState, settings: &Settings) {
        self.begin_profile_export(canvas, settings);
    }

    /// The Export window, closed as its own button would.
    #[cfg(test)]
    pub(crate) fn close_export(&mut self) {
        self.close_window();
    }

    /// What a save or export just did, once, to be said in the status bar.
    pub fn take_done(&mut self) -> Option<String> {
        self.done.take()
    }

    /// What the export just said by [`Self::take_done`] left out.
    pub(crate) fn take_left_out(&mut self) -> Option<LeftOut> {
        self.left_out.take()
    }

    /// The app bar's Save (#324): as File ▸ Save.
    pub fn save_now(&mut self, canvas: &AppState) {
        self.save(canvas, false);
    }

    /// File ▸ New from the command search (#946): as the menu, guarded.
    pub fn new_document(&mut self, ctx: &egui::Context, canvas: &mut AppState) {
        self.request(ctx, canvas, Action::New);
    }

    /// File ▸ Open… from the command search (#946).
    pub fn open_dialog(&mut self, ctx: &egui::Context, canvas: &mut AppState) {
        self.request(ctx, canvas, Action::OpenDialog);
    }

    /// File ▸ Save As… from the command search (#946).
    pub fn save_as(&mut self, canvas: &AppState) {
        self.save(canvas, true);
    }

    /// OUTPUT ▸ Export PNG… and File ▸ Export ▸ PNG image… (#332).
    pub fn open_export_png(&mut self, canvas: &AppState, settings: &Settings) {
        self.begin_export("png", canvas, settings);
    }

    /// OUTPUT ▸ Machine profiles… (#325, #286).
    pub fn open_profiles(&mut self) {
        self.profiles.open(None);
    }

    /// The open document's file name, or "Untitled" (the Browser root, #326).
    pub fn doc_name(&self) -> &str {
        self.name.as_deref().unwrap_or("Untitled")
    }

    fn sync_title(&mut self, ctx: &egui::Context, canvas: &AppState) {
        let name = self.doc_name().to_owned();
        let title = format!(
            "{}{name} — Locus",
            if self.dirty(canvas) { "● " } else { "" }
        );
        if title != self.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
    }

    /// The profile manager window and what it asks for (#286).
    fn profile_manager(&mut self, ctx: &egui::Context, settings: &mut Settings) {
        for req in self.profiles.window(ctx, settings, &self.exporters) {
            match req {
                profiles::Request::Import => {
                    #[cfg(not(target_arch = "wasm32"))]
                    match import_profile_dialog(settings) {
                        Ok(Some(id)) => self.profiles.imported(id),
                        Ok(None) => {}
                        Err(e) => self.profiles.error(e),
                    }
                    #[cfg(target_arch = "wasm32")]
                    self.web.pick_profile();
                }
                profiles::Request::Export(p) => {
                    if let Err(e) = save_profile_dialog(&p) {
                        self.profiles.error(e);
                    }
                }
                profiles::Request::Changed(id) => self.profile_edited(&id, settings),
            }
        }
    }

    /// An open export panel showing the profile `id` picks up its edit.
    fn profile_edited(&mut self, id: &str, settings: &Settings) {
        let Some(panel) = &mut self.export else {
            return;
        };
        if panel.profile.as_ref().is_none_or(|p| p.id != id) {
            return;
        }
        let p = locus_export::profile::find(id, &settings.library.machines);
        if let Some(p) = &p {
            panel.format.clone_from(&p.format);
        }
        panel.profile = p;
    }

    /// The File menu entries up to (not including) Samples / Quit.
    pub fn file_menu(&mut self, ui: &mut egui::Ui, canvas: &mut AppState, settings: &Settings) {
        let ctx = ui.ctx().clone();
        if ui.button("New").clicked() {
            self.request(&ctx, canvas, Action::New);
            ui.close();
        }
        if ui
            .add(egui::Button::new("Open…").shortcut_text(ctx.format_shortcut(&open_shortcut())))
            .clicked()
        {
            self.request(&ctx, canvas, Action::OpenDialog);
            ui.close();
        }
        #[cfg(not(target_arch = "wasm32"))]
        ui.add_enabled_ui(!self.recent.is_empty(), |ui| {
            crate::theme::menu_button(ui, "Open recent", |ui| {
                for path in self.recent.clone() {
                    let label = path
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    if ui
                        .button(label)
                        .on_hover_text(path.to_string_lossy())
                        .clicked()
                    {
                        self.request(&ctx, canvas, Action::Open(path));
                        ui.close();
                    }
                }
            });
        });
        #[cfg(not(target_arch = "wasm32"))]
        {
            // Read the folder when the menu opens, not while it stays open.
            let pass = ctx.cumulative_pass_nr();
            if pass > self.menu_pass + 1 {
                self.kept = self.left_over().len();
            }
            self.menu_pass = pass;
            if self.kept > 0
                && ui
                    .button(format!("Unsaved work ({})…", self.kept))
                    .clicked()
            {
                crate::dialog::window_coming(&ctx);
                self.show_unsaved(canvas);
                ui.close();
            }
        }
        if ui
            .button("Import reference…")
            .on_hover_text(
                "Add an SVG or DXF as locked reference geometry to trace, snap and constrain to, or an image (PNG, JPEG, BMP, TIFF, WebP or GIF) to trace over. It is never exported. For an SVG as a picture, use Insert image….",
            )
            .clicked()
        {
            self.begin_import_reference(canvas, Insert::Any);
            ui.close();
        }
        ui.separator();
        if ui.button("Save").clicked() {
            self.save(canvas, false);
            ui.close();
        }
        if ui.button("Save As…").clicked() {
            self.save(canvas, true);
            ui.close();
        }
        let mut manage = false;
        crate::theme::menu_button(ui, "Machine profile", |ui| {
            manage = crate::views::machine_profile::picker_menu(ui, canvas, settings);
        })
        .response
        .on_hover_text(
            "The machine this document is for: new layers' operation, the bed, Machine preview and export (saved with the document)",
        );
        if manage {
            self.open_profiles();
        }
        if ui
            .button("Machine profiles…")
            .on_hover_text("Add, edit, duplicate and delete machine profiles")
            .clicked()
        {
            self.open_profiles();
            ui.close();
        }
        crate::theme::menu_button(ui, "Export", |ui| {
            if ui
                .button("For a machine…")
                .on_hover_text(
                    "Pick a machine profile (LightBurn, Cricut, Silhouette, …) and export with its settings",
                )
                .clicked()
            {
                self.begin_profile_export(canvas, settings);
                ui.close();
            }
            ui.separator();
            crate::theme::checkbox(
                ui,
                &mut self.export_each_layer,
                "Each layer as a separate file",
            )
            .on_hover_text(if cfg!(target_arch = "wasm32") {
                "One file per layer on the same canvas, downloaded as a .zip."
            } else {
                "One file per layer on the same canvas, written to a folder you pick."
            });
            let formats: Vec<(String, String)> = self
                .exporters
                .iter()
                .map(|e| (e.id().to_owned(), e.name().to_owned()))
                .collect();
            for (id, name) in formats {
                if ui.button(format!("{name}…")).clicked() {
                    self.begin_export(&id, canvas, settings);
                    ui.close();
                }
            }
        });
        #[cfg(target_arch = "wasm32")]
        {
            ui.separator();
            ui.weak("Autosaved in this browser only").on_hover_text(
                "Your sketch is autosaved to this browser's storage and restored on \
                 reload. It isn't shared with other browsers or devices — use Save to \
                 keep a copy.",
            );
        }
    }

    // ── Actions ──────────────────────────────────────────────────────────

    fn request(&mut self, ctx: &egui::Context, canvas: &mut AppState, action: Action) {
        // Closing still works (#1041); nothing else starts. The drawing on
        // show was saved, or left, before the open began.
        if self.is_opening() {
            if matches!(action, Action::Quit) {
                self.perform(ctx, canvas, action);
            }
            return;
        }
        if self.dirty(canvas) {
            self.pending = Some(action);
            self.pending_front = true;
        } else {
            self.perform(ctx, canvas, action);
        }
    }

    fn perform(&mut self, ctx: &egui::Context, canvas: &mut AppState, action: Action) {
        match action {
            Action::New => {
                self.replace(canvas, Document::new(), None, None);
                canvas.centre_on_origin();
            }
            Action::Replace(doc) => self.replace(canvas, *doc, None, None),
            Action::OpenDialog => self.begin_open(canvas),
            #[cfg(not(target_arch = "wasm32"))]
            Action::Open(path) => self.open_path(canvas, path),
            Action::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn replace(
        &mut self,
        canvas: &mut AppState,
        doc: Document,
        path: Option<PathBuf>,
        name: Option<String>,
    ) {
        self.replace_made_by(canvas, |canvas| canvas.load(doc), path, name);
    }

    /// [`Self::replace`] with a drawing a worker has already made.
    fn replace_made(
        &mut self,
        canvas: &mut AppState,
        sketcher: locus_doc::Sketcher,
        scene: crate::scene::Scene,
        path: Option<PathBuf>,
        name: Option<String>,
    ) {
        self.replace_made_by(canvas, |c| c.load_made(sketcher, scene), path, name);
    }

    fn replace_made_by(
        &mut self,
        canvas: &mut AppState,
        load: impl FnOnce(&mut AppState),
        path: Option<PathBuf>,
        name: Option<String>,
    ) {
        // The Export window was opened for the file that is going.
        self.close_window();
        load(canvas);
        // An opened file shows its content; New centres the origin (#366).
        canvas.request_fit();
        self.baseline = canvas.document().clone().into();
        self.path = path;
        self.name = name;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.was_at = None;
        }
        self.recovery_clean();
    }

    /// Where Open and Save As start (#965): the folder of the open
    /// drawing's file (or, for recovered work, of where it was), else of the
    /// last file opened or saved. With none of those still there, the system
    /// chooses. Never logged.
    #[cfg(not(target_arch = "wasm32"))]
    fn start_folder(&self) -> Option<PathBuf> {
        [&self.path, &self.was_at]
            .into_iter()
            .flatten()
            .chain(self.recent.first())
            .filter_map(|file| file.parent())
            .find(|folder| folder.is_dir())
            .map(Path::to_path_buf)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn begin_open(&mut self, canvas: &mut AppState) {
        if let Some(path) = pick_open(self.start_folder().as_deref()) {
            self.open_path(canvas, path);
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn begin_open(&mut self, _canvas: &mut AppState) {
        self.web.pick();
    }

    /// Brushes ▸ Import… (#435): adds the brushes of a `.locusbrush` file to
    /// the user's library.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn begin_import_brushes(&mut self, canvas: &mut AppState, settings: &mut Settings) {
        use std::io::Read;
        let Some(path) = crate::owner::file_dialog()
            .add_filter("Locus brushes", &["locusbrush"])
            .pick_file()
        else {
            return;
        };
        // Never reads more than the limit, whatever the file says its size is.
        let limit = locus_export::brushes::MAX_BRUSH_FILE_BYTES as u64;
        let mut bytes = Vec::new();
        let read =
            std::fs::File::open(&path).and_then(|f| f.take(limit + 1).read_to_end(&mut bytes));
        match read.map(|_| String::from_utf8(bytes)) {
            Err(_) => self.error = Some("Could not read the file.".to_owned()),
            Ok(Err(_)) => self.error = Some("This is not a Locus brush file.".to_owned()),
            Ok(Ok(text)) => self.take_brushes(&text, canvas, settings),
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn begin_import_brushes(&mut self, _: &mut AppState, _: &mut Settings) {
        self.web.pick_brushes();
    }

    /// Add the brushes in `text`, an untrusted `.locusbrush` file.
    fn take_brushes(&mut self, text: &str, canvas: &mut AppState, settings: &mut Settings) {
        match locus_export::brushes::parse(text) {
            Ok(b) => {
                let n = locus_export::brushes::add_to_library(&mut settings.library.brushes, &b);
                canvas.doc.notice = Some(match n {
                    0 => "Those brushes are already in the library, or it is full".to_owned(),
                    1 => "Added 1 brush to the library".to_owned(),
                    n => format!("Added {n} brushes to the library"),
                });
            }
            Err(e) => self.error = Some(format!("Could not import: {e}.")),
        }
    }

    /// Preferences ▸ Import library… (#571): picks a `.locuslib` or
    /// `.locusbrush` file. Its text arrives in [`Self::take_library_file`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn begin_import_library(&mut self) {
        use std::io::Read;
        let Some(path) = crate::owner::file_dialog()
            .add_filter("Locus library", &["locuslib", "locusbrush"])
            .pick_file()
        else {
            return;
        };
        // Never reads more than a library may hold, whatever the file says.
        let limit = locus_export::library::MAX_LIBRARY_BYTES
            .max(locus_export::brushes::MAX_BRUSH_FILE_BYTES);
        let mut bytes = Vec::new();
        let read = std::fs::File::open(&path)
            .and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut bytes));
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match read.map(|_| String::from_utf8(bytes)) {
            Err(_) => self.error = Some("Could not read the file.".to_owned()),
            Ok(Err(_)) => self.error = Some("This is not a Locus library file.".to_owned()),
            Ok(Ok(text)) => self.library_file = Some((name, text)),
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn begin_import_library(&mut self) {
        self.web.pick_library();
    }

    /// The library file picked for import, once.
    pub fn take_library_file(&mut self) -> Option<(String, String)> {
        self.library_file.take()
    }

    /// Preferences ▸ Export library… (#571): writes `text` as `name`.
    pub fn export_library(&mut self, name: &str, text: &str) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = pick_save(name, "locuslib", "Locus library")
            && let Err(e) = write_atomic(&path, text.as_bytes())
        {
            self.error = Some(e);
        }
        #[cfg(target_arch = "wasm32")]
        web::Web::download(name, text.as_bytes(), "application/json");
    }

    /// Brushes ▸ Export… (#435): writes a `.locusbrush` file.
    pub fn export_brushes(&mut self, brushes: &[locus_doc::Brush]) {
        let text = match locus_export::brushes::write(brushes) {
            Ok(t) => t,
            Err(e) => {
                self.error = Some(format!("Could not export: {e}."));
                return;
            }
        };
        let name = "brushes.locusbrush";
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = pick_save(name, "locusbrush", "Locus brushes")
            && let Err(e) = write_atomic(&path, text.as_bytes())
        {
            self.error = Some(e);
        }
        #[cfg(target_arch = "wasm32")]
        web::Web::download(name, text.as_bytes(), "application/json");
    }

    /// File ▸ Import reference… (SPEC §13 M4, #243, #390): adds an SVG, DXF,
    /// PNG or JPEG on a new locked Reference layer. It doesn't replace the document, so the
    /// unsaved-changes guard doesn't apply; it is one undo step.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn begin_import_reference(&mut self, canvas: &mut AppState, kind: Insert) {
        use std::io::Read;
        self.reference_kind = kind;
        let Some(path) = crate::owner::file_dialog()
            .add_filter(kind.label(), kind.extensions())
            .pick_file()
        else {
            return;
        };
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        // The larger of the two limits: the importer checks each kind's own.
        let limit = locus_import::raster::MAX_IMPORT_IMAGE_BYTES;
        let mut bytes = Vec::new();
        let read = std::fs::File::open(&path)
            .and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut bytes));
        if read.is_err() {
            self.error = Some("Could not read the file.".to_owned());
        } else if bytes.len() > limit {
            self.error = Some(format!(
                "The file is larger than {} MB, too large to import.",
                limit / (1024 * 1024)
            ));
        } else {
            self.take_reference(canvas, name, bytes);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn begin_import_reference(&mut self, _canvas: &mut AppState, kind: Insert) {
        self.reference_kind = kind;
        self.web.pick_reference(kind.accept());
    }

    /// Insert ▸ Locus drawing… (#942): another drawing added to this one, as
    /// one undo step. It is read as Open reads it, and only read.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn begin_insert_drawing(&mut self, canvas: &mut AppState) {
        let Some(path) = pick_open(self.start_folder().as_deref()) else {
            return;
        };
        match read_document(&path) {
            Ok((doc, note)) => self.insert_drawing(canvas, &doc, note),
            Err(msg) => self.error = Some(msg),
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn begin_insert_drawing(&mut self, _canvas: &mut AppState) {
        self.web.pick_drawing();
    }

    /// The command is sent the drawing as read, so a picture that failed the
    /// check in reading is already gone from it.
    fn insert_drawing(&mut self, canvas: &mut AppState, doc: &Document, note: Option<String>) {
        let result = locus_doc::file::save(doc)
            .map_err(|e| e.to_string())
            .and_then(|text| canvas.begin_place(text).map_err(|e| e.to_string()));
        match result {
            Ok(applied) => {
                if let Some(line) = insert_line(applied.inserted.as_ref(), note) {
                    canvas.say(line);
                }
            }
            Err(e) => self.error = Some(format!("Could not insert the drawing: {e}.")),
        }
    }

    /// Import `bytes`, or ask first when the document would keep a smaller
    /// copy of an image (#533).
    fn take_reference(&mut self, canvas: &mut AppState, name: String, bytes: Vec<u8>) {
        // BMP, TIFF, WebP and GIF become PNG first (#630), so a large one
        // is offered the smaller copy too.
        let bytes = match locus_import::raster::convert(&bytes) {
            Ok(Some(c)) if c.first_frame_only => {
                // Converted here, so the importer can't tell: say it with
                // the import's result.
                self.import_note = Some(format!(
                    "The {} is animated: only its first frame is imported.",
                    c.from
                ));
                c.png
            }
            Ok(Some(c)) => c.png,
            Ok(None) => bytes,
            Err(e) => {
                self.import_note = None;
                self.error = Some(format!("Could not import the image: {e}."));
                return;
            }
        };
        match locus_import::raster::plan(&bytes) {
            Ok(plan) if plan.downsampled.is_some() => {
                self.large_image = Some(LargeImage { name, bytes, plan });
            }
            // Anything else, damage included, is the importer's to report.
            _ => self.add_reference(canvas, &name, &bytes),
        }
    }

    /// "Import downsampled?" for a large image (#533).
    fn large_image_dialog(&mut self, ctx: &egui::Context, canvas: &mut AppState) {
        let Some(img) = &self.large_image else {
            return;
        };
        let (mut import, mut cancel) = (false, false);
        let text = large_image_text(&img.plan, img.bytes.len());
        crate::dialog::Dialog::new("Large image")
            .short()
            .show(ctx, |ui| {
                crate::dialog::body(ui, |ui| ui.label(text));
                let kind = crate::dialog::Confirm::Primary;
                let a = crate::dialog::footer(ui, "Import downsampled", "Cancel", kind, Ok(()));
                import = a == Some(crate::dialog::Answer::Confirm);
                cancel = a == Some(crate::dialog::Answer::Cancel);
            });
        if import && let Some(img) = self.large_image.take() {
            self.add_reference(canvas, &img.name, &img.bytes);
        } else if cancel {
            self.large_image = None;
        }
    }

    /// Parses `bytes` and applies the import as one undo step. Failures are
    /// shown and change nothing; messages never contain the file name.
    fn add_reference(&mut self, canvas: &mut AppState, name: &str, bytes: &[u8]) {
        // An SVG or DXF file is placed by the user (#954). An image is
        // centred on the origin (#838), an SVG inserted as one included.
        if self.reference_kind != Insert::Image
            && locus_doc::image::ImageFormat::sniff(bytes).is_none()
        {
            self.add_vector(canvas, name, bytes);
            return;
        }
        let centre = locus_geom::Vec2::ZERO;
        let import = if self.reference_kind == Insert::Image {
            locus_import::picture_command_at
        } else {
            locus_import::reference_command_at
        };
        match import(canvas.document(), name, bytes, centre) {
            Ok((cmd, warnings)) => {
                let image = matches!(&cmd, locus_doc::Command::Compound { commands, .. }
                    if commands.iter().any(|c| matches!(c, locus_doc::Command::AddImage { .. })));
                // A picture is placed as the other inserts are (#984).
                let done = if image {
                    canvas.begin_place_picture(cmd)
                } else {
                    canvas.apply_placed(&cmd)
                };
                match done {
                    Ok(()) => {
                        let svg = locus_doc::image::ImageFormat::sniff(bytes).is_none();
                        let mut msg = String::from(if image && svg {
                            "Imported the SVG as a picture, on a locked reference layer. It is never exported. For lines you can snap to, use Insert SVG."
                        } else if image {
                            "Imported as a locked reference image. It is never exported; set its opacity and size in the Inspector."
                        } else {
                            "Imported as a locked reference layer. It is never exported; snap and constrain to it."
                        });
                        for w in warnings.into_iter().chain(self.import_note.take()) {
                            msg.push('\n');
                            msg.push_str(&w);
                        }
                        self.reference_notice = Some(msg);
                    }
                    Err(e) => self.error = Some(format!("Could not import the file: {e}.")),
                }
            }
            Err(e) => self.error = Some(format!("Could not import the file: {e}.")),
        }
    }

    fn add_vector(&mut self, canvas: &mut AppState, name: &str, bytes: &[u8]) {
        let result = locus_import::read_vector(name, bytes)
            .map_err(|e| e.to_string())
            .and_then(|v| {
                canvas
                    .begin_place_reference(v.name, v.shapes)
                    .map_err(|e| e.to_string())?;
                Ok(v.warnings)
            });
        match result {
            Ok(warnings) => {
                let mut msg = String::from(
                    "Imported as a locked reference layer. It is never exported; snap and constrain to it.",
                );
                for w in warnings.into_iter().chain(self.import_note.take()) {
                    msg.push('\n');
                    msg.push_str(&w);
                }
                self.reference_notice = Some(msg);
            }
            Err(e) => self.error = Some(format!("Could not import the file: {e}.")),
        }
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn open_for_test(&mut self, canvas: &mut AppState, path: PathBuf) {
        self.open_path(canvas, path);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn open_path(&mut self, canvas: &mut AppState, path: PathBuf) {
        let from = path.clone();
        self.start_opening(canvas, open::From::File(path), move || read_drawing(&from));
    }

    /// What follows a drawing that was opened, or that could not be.
    fn opened_from(
        &mut self,
        canvas: &mut AppState,
        from: open::From,
        answer: Result<open::Opened, String>,
    ) {
        match from {
            #[cfg(not(target_arch = "wasm32"))]
            open::From::File(path) => match answer {
                Ok(o) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    self.replace_made(canvas, o.sketcher, o.scene, Some(path.clone()), name);
                    self.remember(path);
                    self.notice = o.note;
                }
                Err(msg) => {
                    self.recent.retain(|p| p != &path);
                    self.error = Some(msg);
                }
            },
            #[cfg(not(target_arch = "wasm32"))]
            open::From::Copy { left, lock, told } => {
                self.recovered(canvas, *left, lock, told, answer)
            }
            #[cfg(target_arch = "wasm32")]
            open::From::Picked(name) => match answer {
                Ok(o) => {
                    self.replace_made(canvas, o.sketcher, o.scene, None, Some(name));
                    self.notice = o.note;
                }
                Err(e) => self.error = Some(e),
            },
            #[cfg(target_arch = "wasm32")]
            open::From::Restored => match answer {
                Ok(o) => {
                    canvas.load_made(o.sketcher, o.scene);
                    // Never downloaded: stays "unsaved" so the guard applies.
                    self.baseline = Document::new().into();
                    self.web.mark_saved(canvas.document());
                    self.notice =
                        Some("Restored your autosaved sketch from this browser.".to_owned());
                }
                // Nothing usable stored: the next change replaces it.
                Err(_) => self.web.mark_saved(&Document::new()),
            },
        }
    }

    /// Browser: save is a download (the browser decides where it goes).
    #[cfg(target_arch = "wasm32")]
    fn save(&mut self, canvas: &AppState, _force_dialog: bool) -> bool {
        if self.is_opening() {
            return false;
        }
        let text = match locus_doc::file::save(canvas.document()) {
            Ok(t) => t,
            Err(e) => {
                self.error = Some(format!("Could not save: {e}."));
                return false;
            }
        };
        let name = self.name.clone().unwrap_or_else(untitled);
        web::Web::download(&name, text.as_bytes(), "application/octet-stream");
        self.name = Some(name);
        self.baseline = canvas.document().clone().into();
        self.done = Some("Saved: the browser is downloading the file".to_owned());
        true
    }

    /// Save to the current path, or ask for one. Returns whether it saved.
    #[cfg(not(target_arch = "wasm32"))]
    fn save(&mut self, canvas: &AppState, force_dialog: bool) -> bool {
        if self.is_opening() {
            return false;
        }
        let path = match (&self.path, force_dialog) {
            (Some(p), false) => p.clone(),
            _ => {
                // With a path this is Save As, which offers the new ending.
                // Without one, a recovered `.locus` drawing keeps its name,
                // so that it goes back over its own file (#943).
                let name = match (&self.path, &self.name) {
                    (Some(_), Some(name)) => save_as_name(name),
                    (None, Some(name)) => name.clone(),
                    (_, None) => untitled(),
                };
                let Some(p) = pick_save_drawing(self.start_folder().as_deref(), &name) else {
                    return false;
                };
                p
            }
        };
        match write_document(&path, canvas.document()) {
            Ok(()) => {
                self.baseline = canvas.document().clone().into();
                self.name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                self.path = Some(path.clone());
                self.remember(path);
                self.done = Some("Saved".to_owned());
                self.was_at = None;
                self.recovery_clean();
                true
            }
            Err(msg) => {
                self.error = Some(msg);
                false
            }
        }
    }

    /// Validate, then either write straight away (nothing to report) or open
    /// the pre-export panel. Export always goes through validation (#128, #133).
    /// The document's machine profile, if it has one, supplies the colours,
    /// hairlines and bed check whatever the format (SPEC §7, #419).
    fn begin_export(&mut self, format: &str, canvas: &AppState, settings: &Settings) {
        if self.is_opening() {
            return;
        }
        let profile = crate::views::machine_profile::current(canvas.document(), settings);
        let per_layer = self.export_each_layer;
        self.background.abandon();
        self.deferred.leave_window();
        self.background.forget_changed(canvas, true);
        // A PNG always asks for its resolution and background first (#332),
        // and a PDF whether to compress it (#1045).
        // With the Export window already open, that window becomes this
        // format's and comes to the front, rather than staying behind while
        // a file is written past it.
        if matches!(format, "png" | "pdf") || self.export.is_some() {
            self.open_window(format.to_owned(), profile, false, per_layer);
        } else {
            self.background.place(
                canvas,
                background::Order {
                    format: format.to_owned(),
                    fix: false,
                    profile,
                    per_layer: per_layer && !self.deferred.is(format),
                    selection: None,
                    ask_first: true,
                    accepted: None,
                },
            );
        }
        self.advance(canvas, settings);
    }

    /// Open the export panel with the machine-profile picker (SPEC §7, #238).
    /// The document's remembered profile is preselected; otherwise generic SVG.
    fn begin_profile_export(&mut self, canvas: &AppState, settings: &Settings) {
        if self.is_opening() {
            return;
        }
        let profile = canvas
            .document()
            .profile()
            .and_then(|id| locus_export::profile::find(id, &settings.library.machines))
            .or_else(|| locus_export::profile::find("generic-svg", &[]));
        let format = profile
            .as_ref()
            .map_or_else(|| "svg".to_owned(), |p| p.format.clone());
        self.background.abandon();
        self.background.forget_changed(canvas, true);
        self.open_window(format, profile, true, self.export_each_layer);
        self.advance(canvas, settings);
    }

    /// Desktop: the files of a per-layer export, into one folder.
    #[cfg(not(target_arch = "wasm32"))]
    fn save_layers(&mut self, files: &[(String, Vec<u8>)]) -> bool {
        let Some(dir) = layers_folder() else {
            return false;
        };
        let existing: Vec<&str> = files
            .iter()
            .filter(|(n, _)| dir.join(n).exists())
            .map(|(n, _)| n.as_str())
            .collect();
        if !existing.is_empty() && !replace_files(&existing) {
            return false;
        }
        for (name, bytes) in files {
            if let Err(msg) = write_atomic(&dir.join(name), bytes) {
                self.error = Some(msg);
                return false;
            }
        }
        self.done = Some(format!("Exported {} files", files.len()));
        true
    }

    /// The bytes the window's Export… would write now.
    #[cfg(test)]
    fn run_exporter(
        &mut self,
        format: &str,
        prepared: &Prepared,
    ) -> Option<locus_export::Exported> {
        self.exporters.get(format)?.export(&prepared.model).ok()
    }

    /// The pre-export panel: fixes applied, errors (which block export) and
    /// warnings, each selectable to highlight its entities on the canvas.
    fn export_panel(
        &mut self,
        ctx: &egui::Context,
        canvas: &mut AppState,
        settings: &mut Settings,
    ) {
        self.export_panel_sized(ctx, canvas, settings, [560.0, 680.0]);
    }

    /// [`Self::export_panel`], opening at `size` points the first time.
    fn export_panel_sized(
        &mut self,
        ctx: &egui::Context,
        canvas: &mut AppState,
        settings: &mut Settings,
        size: [f32; 2],
    ) {
        self.advance(canvas, settings);
        self.update_preview(canvas);
        self.export_wait_message(ctx);
        let Some((format, fixed, profile)) = self
            .export
            .as_ref()
            .map(|p| (p.format.clone(), p.fixed, p.profile.clone()))
        else {
            return;
        };
        // What is shown, if it is what would be prepared now.
        let shown = self.kept_for(
            settings,
            &format,
            fixed,
            profile.as_ref(),
            canvas.view.leave_out_covered,
        );
        let ordered =
            self.background.order().is_some_and(|o| !o.ask_first) || self.deferred.writing_window();
        let busy = ordered || shown.is_none();
        if !busy {
            self.background.quiet();
        }
        let Some(panel) = self.export.as_mut() else {
            return;
        };
        let blocked =
            |p: &Prepared, extra: &[ExtraFinding]| p.blocked() || extra.iter().any(|f| f.error);
        enum Do {
            Fix,
            Regrade,
            Export,
            Cancel,
        }
        let mut open = true;
        let mut act = None;
        let mut picked_error: Option<String> = None;
        let mut select: Option<Vec<EntityId>> = None;
        // After a pick here, once any question about the layers is answered,
        // this window comes back with the keyboard on Machine (#854). A new
        // format gives it a new title, so it is a new window.
        let back = panel.to_machine
            && canvas.view.profile_offer.is_none()
            && !crate::dialog::modal_open(ctx);
        if back {
            self.export_front = true;
        }
        let available = self.exporters.get(&panel.format).is_some();
        let fixable = shown.as_ref().is_some_and(|s| {
            s.report.issues.iter().any(|i| {
                matches!(
                    i.kind,
                    locus_export::IssueKind::DuplicateSegment | locus_export::IssueKind::Degenerate
                )
            })
        });
        let title = self
            .exporters
            .get(&panel.format)
            .map_or_else(|| "Export".to_owned(), |e| e.name().to_owned());
        crate::dialog::Dialog::new(format!("Export {title}"))
            .front(std::mem::take(&mut self.export_front))
            .open(&mut open)
            .default_size(size)
            .min_size(EXPORT_MIN_SIZE)
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                // Nothing is changed under an export being written; Cancel,
                // below, still works.
                ui.add_enabled_ui(!ordered, |ui| {
                if panel.picker {
                    profile_picker(
                        ui,
                        panel,
                        canvas,
                        settings,
                        &self.exporters,
                        &mut picked_error,
                        &mut self.profiles,
                        back,
                    );
                }
                // Widgets are numbered in the order drawn, and the keyboard
                // follows the number (#854). A child area takes one however
                // much is in it, so what comes after the findings, or after a
                // part of them that comes and goes, keeps its own.
                ui.scope(|ui| {
                    let Some(shown) = &shown else {
                        return;
                    };
                    ui.scope(|ui| {
                            let counts = shown.report.counts();
                            let extra_errors = shown.extra.iter().filter(|f| f.error).count();
                            let errors = counts.errors + extra_errors;
                            // The tick holds only for the errors and format it was given for.
                            if panel.accepted.as_ref().is_some_and(|a| {
                                *a != Accepted::of(&panel.format, shown, &shown.extra)
                            }) {
                                panel.accepted = None;
                            }
                            ui.label(format!(
                                "{} error(s), {} warning(s)",
                                counts.errors + extra_errors,
                                counts.warnings + shown.extra.len() - extra_errors
                            ));
                            for f in &shown.fixes {
                                ui.weak(format!("Fixed: {}", f.message));
                            }
                            // The findings scroll, leaving room for the buttons (#559).
                            egui::ScrollArea::vertical()
                                .id_salt("export-findings")
                                .max_height(
                                    (ui.available_height() - if errors > 0 { 210.0 } else { 150.0 })
                                        .clamp(40.0, 180.0),
                                )
                                .show(ui, |ui| crate::theme::follow_focus_in(ui, |ui| {
                                    for issue in &shown.report.issues {
                                        let colour = match issue.severity {
                                            Severity::Error => ui.visuals().error_fg_color,
                                            Severity::Warning => ui.visuals().warn_fg_color,
                                            Severity::Info => ui.visuals().weak_text_color(),
                                        };
                                        let text = egui::RichText::new(&issue.message).color(colour);
                                        if ui
                                            .selectable_label(false, text)
                                            .on_hover_text("Click to highlight on the canvas")
                                            .clicked()
                                        {
                                            select = Some(issue.entities.clone());
                                        }
                                    }
                                    for f in &shown.extra {
                                        let colour = if f.error {
                                            ui.visuals().error_fg_color
                                        } else {
                                            ui.visuals().warn_fg_color
                                        };
                                        let text = egui::RichText::new(&f.message).color(colour);
                                        if ui
                                            .selectable_label(false, text)
                                            .on_hover_text(
                                                "From a validator plugin. Click to highlight on the canvas",
                                            )
                                            .clicked()
                                        {
                                            select = Some(f.entities.clone());
                                        }
                                    }
                                }));
                    });
                    // Beside the note about them (#877).
                    if shown.covered > 0 {
                        let mut leave_out = canvas.view.leave_out_covered;
                        if crate::theme::checkbox(ui, &mut leave_out, LEAVE_OUT)
                            .on_hover_text(LEAVE_OUT_TIP)
                            .changed()
                        {
                            canvas.set_leave_out_covered(leave_out);
                        }
                    }
                    // A note, not a finding: what a picture's trim leaves
                    // under the fills (#877). No machine reads a PNG.
                    ui.scope(|ui| {
                        if let Some(note) = hidden_ends_note(&panel.format, shown.left_under) {
                            let blue = crate::theme::tokens(ui).accent;
                            ui.add(
                                egui::Label::new(egui::RichText::new(note).color(blue))
                                    .wrap()
                                    .sense(egui::Sense::focusable_noninteractive()),
                            );
                        }
                    });
                    // A note, not a finding: colours the file won't have (#889).
                    ui.scope(|ui| {
                        let keep: Option<std::collections::BTreeSet<_>> = (panel.format == "png"
                            && self.png_selection)
                            .then(|| canvas.selected().into_iter().collect());
                        // #893: blue, so it stands out; "Note:" says it too.
                        let blue = crate::theme::tokens(ui).accent;
                        for note in lost_fill_notes(&panel.format, &shown.model, keep.as_ref()) {
                            ui.add(
                                egui::Label::new(egui::RichText::new(note).color(blue))
                                    .wrap()
                                    .sense(egui::Sense::focusable_noninteractive()),
                            );
                        }
                    });
                    let errors = shown.report.counts().errors
                        + shown.extra.iter().filter(|f| f.error).count();
                    ui.scope(|ui| {
                            if blocked(shown, &shown.extra) {
                                let mut anyway = panel.accepted.is_some();
                                let text = format!(
                                    "Export anyway ({errors} error{})",
                                    if errors == 1 { "" } else { "s" }
                                );
                                if crate::theme::checkbox(ui, &mut anyway, text).changed() {
                                    panel.accepted = anyway.then(|| {
                                        Accepted::of(&panel.format, shown, &shown.extra)
                                    });
                                }
                                for warning in override_warnings(&panel.format, shown) {
                                    ui.colored_label(ui.visuals().warn_fg_color, warning);
                                }
                                if panel.accepted.is_none() {
                                    ui.label(
                                        "Errors block export. Fix them in the sketch or apply the auto-fixes.",
                                    );
                                }
                            }
                    });
                        if panel.format == "png" {
                            png_options(
                                ui,
                                &mut self.png,
                                &mut self.png_selection,
                                &shown.model,
                                canvas.selected().len(),
                            );
                        }
                        if matches!(panel.format.as_str(), "svg" | "pdf" | "png")
                            && shown.gradients > 0
                            && gradients_options(ui, &mut settings.export_gradients, shown.unhatched)
                        {
                            act = Some(Do::Regrade);
                        }
                        if panel.format == "pdf" {
                            // Read when the file is written, so nothing is
                            // prepared again for it.
                            crate::theme::checkbox(
                                ui,
                                &mut settings.export_pdf_compress,
                                "Compress the file (smaller)",
                            )
                            .on_hover_text(
                                "The drawing looks the same. Untick for a program that can't \
                                 read a compressed file.",
                            );
                        }
                });
                // A plugin format written in the background is one file.
                let one_file = self.deferred.is(&panel.format);
                if !one_file {
                    crate::theme::checkbox(
                        ui,
                        &mut panel.per_layer,
                        "Export each layer as a separate file",
                    )
                    .on_hover_text(if cfg!(target_arch = "wasm32") {
                        "One file per layer on the same canvas, downloaded as a .zip."
                    } else {
                        "One file per layer on the same canvas, written to a folder you pick."
                    });
                }
                if panel.per_layer && !one_file {
                    // Same page and origin on purpose (#457): LightBurn and
                    // Cricut place each file where the others are.
                    ui.weak(
                        "Each file has only its layer's shapes and fills, on the same page and origin as the others, so the layers line up when imported.",
                    );
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            fixable && !panel.fixed,
                            egui::Button::new("Apply auto-fixes"),
                        )
                        .on_hover_text(
                            "Merge duplicate segments and drop zero-length ones in the \
                             exported geometry. Your sketch is not changed.",
                        )
                        .clicked()
                    {
                        act = Some(Do::Fix);
                    }
                });
                });
                let ready = if ordered {
                    Err("Still writing the export")
                } else if shown.is_none() {
                    Err("Still preparing the export")
                } else if !available {
                    Err("This format's exporter is not installed")
                } else if self.deferred.blocks(&panel.format) {
                    Err("Still writing the last export")
                } else if shown.as_ref().is_some_and(|s| {
                    locus_export::stops_export(blocked(s, &s.extra), panel.accepted.is_some())
                }) {
                    Err("Errors block export")
                } else {
                    Ok(())
                };
                panel
                    .wait
                    .show(ui, &mut self.background, busy, ready.is_ok());
                let kind = crate::dialog::Confirm::Primary;
                let answer = crate::dialog::footer(ui, "Export…", "Cancel", kind, ready);
                match answer {
                    Some(crate::dialog::Answer::Confirm) => act = Some(Do::Export),
                    Some(crate::dialog::Answer::Cancel) => act = Some(Do::Cancel),
                    None => {}
                }
                // Where the job lands on the bed (#443): the same view and
                // placement as the Machine preview pane, below everything
                // else and taking all the room left (#559).
                if let Some(bed) = panel.profile.as_ref().and_then(|p| p.bed) {
                    if ordered {
                        ui.disable();
                    }
                    ui.separator();
                    // One state for every format's window, remembered.
                    let fold = egui::Id::unique("locus.export.placement");
                    let header = egui::collapsing_header::CollapsingState::load_with_default_open(
                        ui.ctx(),
                        fold,
                        true,
                    );
                    let (toggle, ..) = header
                        .show_header(ui, |ui| ui.label("Placement on the bed"))
                        .body_unindented(|ui| {
                            let room = ui.available_height();
                            egui::ScrollArea::vertical()
                                .id_salt("export-placement")
                                .auto_shrink([false, true])
                                .show(ui, |ui| crate::theme::follow_focus_in(ui, |ui| {
                                    // The last lines stay while the next
                                    // are made.
                                    if let Some(s) = &shown {
                                        panel.drawn = s.paths().clone();
                                    }
                                    let paths = panel.drawn.clone();
                                    let offset = locus_export::prepare::placement(
                                        canvas.document(),
                                        panel.profile.as_ref(),
                                    )
                                    .map_or(locus_geom::Vec2::ZERO, |(o, _)| o);
                                    crate::views::machine_panel::placement_ui(
                                        ui,
                                        &mut self.bed_view,
                                        canvas,
                                        settings.units,
                                        &bed,
                                        &paths,
                                        offset,
                                        crate::views::machine_panel::BedLayout::Fill(room),
                                    );
                                }));
                        });
                    let open = egui::collapsing_header::CollapsingState::load_with_default_open(
                        ui.ctx(),
                        fold,
                        true,
                    )
                    .is_open();
                    crate::theme::name_fold(toggle, "Placement on the bed", open);
                }
            });
        if let Some(ids) = select {
            canvas.select_entities(&ids);
        }
        if !open {
            act = Some(Do::Cancel);
        }
        match act {
            Some(Do::Fix) => panel.fixed = true,
            // Another "Gradients as" choice is seen by what is asked for.
            Some(Do::Regrade) | None => {}
            Some(Do::Export) => {
                let format = panel.format.clone();
                let selection = (format == "png" && self.png_selection)
                    .then(|| canvas.selected().into_iter().collect());
                let order = background::Order {
                    fix: panel.fixed,
                    profile: panel.profile.clone(),
                    per_layer: panel.per_layer && !self.deferred.is(&format),
                    selection,
                    ask_first: false,
                    accepted: panel.accepted.clone(),
                    format,
                };
                if order.format == "png" {
                    // The writers look the format up: give them these settings.
                    self.exporters
                        .register(Box::new(locus_export::PngExporter { options: self.png }));
                }
                // Asked again whether the drawing is still the one shown.
                self.background.forget_changed(canvas, true);
                self.background.place(canvas, order);
            }
            Some(Do::Cancel) => self.close_window(),
        }
        // What that changed is started at once.
        self.advance(canvas, settings);
        if picked_error.is_some() {
            self.error = picked_error;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn remember(&mut self, path: PathBuf) {
        push_recent(&mut self.recent, path);
    }

    /// Browser: pick results, restore and debounced autosave.
    #[cfg(target_arch = "wasm32")]
    fn web_update(&mut self, ctx: &egui::Context, canvas: &mut AppState, settings: &mut Settings) {
        let now = ctx.input(|i| i.time);
        for msg in self.web.poll(now) {
            match msg {
                web::Msg::Picked(Ok(Some((name, text)))) => {
                    self.start_opening(canvas, open::From::Picked(name), move || {
                        read_text_in(&text)
                    });
                }
                web::Msg::Picked(Ok(None)) => {}
                web::Msg::Picked(Err(msg)) => self.error = Some(msg),
                web::Msg::PickedReference(Ok(Some((name, bytes)))) => {
                    self.take_reference(canvas, name, bytes);
                }
                web::Msg::PickedReference(Ok(None)) => {}
                web::Msg::PickedDrawing(Ok(Some((_, text)))) => match parse_document(&text) {
                    Ok((doc, note)) => self.insert_drawing(canvas, &doc, note),
                    Err(e) => self.error = Some(format!("Could not open the file: {e}.")),
                },
                web::Msg::PickedDrawing(Ok(None)) => {}
                web::Msg::PickedDrawing(Err(msg)) => self.error = Some(msg),
                web::Msg::PickedProfile(Ok(Some((_, text)))) => {
                    match profiles::import(&text, settings) {
                        Ok(id) => self.profiles.imported(id),
                        Err(e) => self.profiles.error(e),
                    }
                }
                web::Msg::PickedBrushes(Ok(Some((_, text)))) => {
                    self.take_brushes(&text, canvas, settings);
                }
                web::Msg::PickedBrushes(Ok(None)) => {}
                web::Msg::PickedLibrary(Ok(Some(file))) => self.library_file = Some(file),
                web::Msg::PickedLibrary(Ok(None)) => {}
                web::Msg::PickedLibrary(Err(msg)) => self.error = Some(msg),
                web::Msg::PickedBrushes(Err(msg)) => self.error = Some(msg),
                web::Msg::PickedProfile(Ok(None)) => {}
                web::Msg::PickedProfile(Err(msg)) => self.profiles.error(msg),
                web::Msg::PickedReference(Err(msg)) => self.error = Some(msg),
                web::Msg::Restore(text) => {
                    // Only if the user has not started on something else yet.
                    let untouched = !self.dirty(canvas) && self.name.is_none();
                    match text {
                        Some(text) if untouched => {
                            self.start_opening(canvas, open::From::Restored, move || {
                                read_text_in(&text)
                            });
                        }
                        // Nothing stored, or the user got going first: the
                        // next change replaces the stored copy.
                        _ => self.web.mark_saved(&Document::new()),
                    }
                }
                web::Msg::AutosaveDone(_) => {}
            }
        }
        // Not over the stored copy while it is being restored (#1041).
        if !self.is_opening() {
            self.web.tick_autosave(now, canvas.document());
        }
    }

    /// Go on with what "Unsaved changes" was asked about.
    fn answer(&mut self, ctx: &egui::Context, canvas: &mut AppState, action: Action) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = canvas;
            self.answered = Some(Answered {
                action,
                held: Box::new(canvas.document().clone()),
                cleared: false,
            });
            ctx.request_repaint();
        }
        // The browser's file picker needs the click itself.
        #[cfg(target_arch = "wasm32")]
        self.perform(ctx, canvas, action);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_answer(&mut self, ctx: &egui::Context, canvas: &mut AppState) {
        let Some(mut answered) = self.answered.take() else {
            return;
        };
        if !answered.cleared {
            answered.cleared = true;
            self.answered = Some(answered);
            ctx.request_repaint();
        } else if *canvas.document() != *answered.held {
            // Changed since the answer, by an MCP client say: ask again.
            self.request(ctx, canvas, answered.action);
        } else {
            self.perform(ctx, canvas, answered.action);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context, canvas: &mut AppState, settings: &mut Settings) {
        #[cfg(not(target_arch = "wasm32"))]
        self.finish_answer(ctx, canvas);
        self.export_panel(ctx, canvas, settings);
        self.profile_manager(ctx, settings);
        #[cfg(not(target_arch = "wasm32"))]
        self.offer_dialog(ctx, canvas);
        if self.pending.is_some() {
            let mut choice = None;
            crate::dialog::Dialog::new("Unsaved changes")
                .front(std::mem::take(&mut self.pending_front))
                .short()
                .show(ctx, |ui| {
                    ui.label("Save your changes before continuing?");
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            choice = Some(true);
                        }
                        if ui.button("Don't save").clicked() {
                            choice = Some(false);
                        }
                        let kind = crate::dialog::Confirm::Destructive;
                        // Cancel is the safe button: the keyboard starts there.
                        let cancel = ui.button("Cancel");
                        crate::dialog::focus_when_opens(ui, &cancel);
                        if cancel.clicked() || crate::dialog::keys(ui, kind, false).is_some() {
                            self.pending = None;
                        }
                    });
                });
            if let Some(save_first) = choice
                && let Some(action) = self.pending.take()
                // A cancelled or failed save keeps the user where they are.
                // Profile edits only matter to quitting: they outlast the
                // document (#712).
                && (!save_first
                    || (!matches!(action, Action::Quit) || self.profiles.save_edits(settings))
                        && (!self.dirty(canvas) || self.save(canvas, false)))
            {
                self.answer(ctx, canvas, action);
            }
        }
        if let Some(msg) = self.notice.clone() {
            crate::dialog::Dialog::new("Restored")
                .short()
                .show(ctx, |ui| {
                    crate::dialog::message(ui, msg);
                    ui.weak("Autosave is stored in this browser only.");
                    let kind = crate::dialog::Confirm::Primary;
                    if crate::dialog::footer(ui, "OK", "", kind, Ok(())).is_some() {
                        self.notice = None;
                    }
                });
        }
        self.large_image_dialog(ctx, canvas);
        if let Some(msg) = self.reference_notice.clone() {
            crate::dialog::Dialog::new("Reference imported")
                .short()
                .show(ctx, |ui| {
                    crate::dialog::message(ui, msg);
                    let kind = crate::dialog::Confirm::Primary;
                    if crate::dialog::footer(ui, "OK", "", kind, Ok(())).is_some() {
                        self.reference_notice = None;
                    }
                });
        }
        if let Some(msg) = self.error.clone() {
            crate::dialog::Dialog::new("Error").short().show(ctx, |ui| {
                // Said at once by a screen reader, and again with the
                // OK button the dialog opens on (#642).
                crate::dialog::message(ui, msg);
                let kind = crate::dialog::Confirm::Primary;
                if crate::dialog::footer(ui, "OK", "", kind, Ok(())).is_some() {
                    self.error = None;
                }
            });
        }
    }
}

/// An image past the document's limits, not imported yet (#533).
#[derive(Debug)]
struct LargeImage {
    name: String,
    bytes: Vec<u8>,
    plan: locus_import::raster::ImportPlan,
}

/// Why a large image is imported smaller, and what that changes.
fn large_image_text(plan: &locus_import::raster::ImportPlan, file_bytes: usize) -> String {
    let (w, h) = plan.size;
    let (dw, dh) = plan.downsampled.unwrap_or(plan.size);
    format!(
        "This image is {w} × {h} pixels ({:.1} megapixels, {:.1} MB), more than a document keeps \
         whole (16 384 pixels a side, 64 megapixels, 32 MB).\n\n\
         It can be imported as a copy of up to {dw} × {dh} pixels. Its real size, Calibrate and \
         Auto trace work as for any image; the original file isn't stored in the document.",
        f64::from(w) * f64::from(h) / 1e6,
        file_bytes as f64 / (1024.0 * 1024.0),
    )
}

/// The smallest export window: its buttons always fit (#559).
const EXPORT_MIN_SIZE: [f32; 2] = [400.0, 320.0];

/// Open pre-export panel.
#[derive(Debug)]
struct ExportPanel {
    /// Id of the exporter in [`locus_export::Registry`].
    format: String,
    /// Auto-fixes have been applied to `prepared`.
    fixed: bool,
    /// The bed preview's lines, from the last export prepared for this
    /// window.
    drawn: std::sync::Arc<Vec<crate::views::canvas::MachinePath>>,
    /// The machine profile in force (colour mapping, bed), if any.
    profile: Option<MachineProfile>,
    /// Show the profile picker (the "For a machine…" entry).
    picker: bool,
    /// A machine was picked here: the keyboard goes to the Machine box once
    /// nothing is in the way (#854).
    to_machine: bool,
    /// Write one file per layer instead of one file (#291).
    per_layer: bool,
    /// The errors the user ticked "Export anyway" for (#809). `None` while
    /// unticked: every new window starts so, and it goes back to `None` when
    /// the format or the errors change, since the user agreed to those only.
    accepted: Option<Accepted>,
    /// The line above the buttons, where the keyboard waits.
    wait: wait::Line,
}

/// What an "Export anyway" tick agreed to: the format and the errors.
#[derive(Debug, Clone, PartialEq)]
struct Accepted {
    format: String,
    errors: Vec<(String, Vec<EntityId>)>,
}

impl Accepted {
    fn of(format: &str, prepared: &Prepared, extra: &[ExtraFinding]) -> Self {
        let built_in = prepared
            .report
            .issues
            .iter()
            .filter(|i| i.severity == Severity::Error)
            .map(|i| (i.message.clone(), i.entities.clone()));
        let plugins = extra
            .iter()
            .filter(|f| f.error)
            .map(|f| (f.message.clone(), f.entities.clone()));
        Self {
            format: format.to_owned(),
            errors: built_in.chain(plugins).collect(),
        }
    }
}

/// What can go wrong with the machine if these errors are ignored (#809), in
/// the words shown under the "Export anyway" tickbox. Only errors on Cut
/// layers say what goes wrong; a cutter or plotter file without a Cut layer
/// asks the user to look first.
fn override_warnings(format: &str, prepared: &Prepared) -> Vec<&'static str> {
    let cuts = |layer| {
        prepared
            .model
            .layers
            .iter()
            .any(|l| l.id == layer && l.operation.kind() == OperationKind::Cut)
    };
    let on_cut = |kind| {
        prepared
            .report
            .issues
            .iter()
            .any(|i| i.severity == Severity::Error && i.kind == kind && cuts(i.layer))
    };
    let mut out = Vec::new();
    if on_cut(locus_export::IssueKind::DuplicateSegment) {
        out.push("Some lines will be cut twice.");
    }
    if on_cut(locus_export::IssueKind::OpenPath) {
        out.push("Open paths won't cut a piece free.");
    }
    let has_cut_layer = prepared
        .model
        .layers
        .iter()
        .any(|l| l.operation.kind() == OperationKind::Cut);
    if matches!(format, "dxf" | "hpgl") && !has_cut_layer {
        out.push("Check the result before you cut it.");
    }
    out
}

#[cfg(test)]
thread_local! {
    /// How many times this thread has prepared an export.
    static PREPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What preparing for `format` makes, without the worker or what is kept.
#[cfg(test)]
fn prepare_as(
    doc: &locus_doc::Document,
    fix: bool,
    profile: Option<&locus_export::MachineProfile>,
    format: &str,
    gradients: locus_export::GradientsAs,
) -> Prepared {
    let mode = shown::gradients_for(format, gradients);
    locus_export::prepare_with(doc, fix, profile, mode)
}

/// What the Export window says when a picture with its covered lines left out
/// still holds `n` lines' hidden ends (#877).
fn hidden_ends_note(format: &str, n: usize) -> Option<String> {
    let lines = if n == 1 { "line" } else { "lines" };
    (n > 0 && matches!(format, "svg" | "pdf")).then(|| {
        format!(
            "Note: Hidden ends of {n} {lines} stay in this file. Choose your machine to leave \
             them out."
        )
    })
}

/// One line for each layer whose coloured areas the file won't have (#889).
fn lost_fill_notes(
    format: &str,
    model: &locus_export::ExportModel,
    keep: Option<&std::collections::BTreeSet<locus_doc::EntityId>>,
) -> Vec<String> {
    lost_fills_said(format, model, keep, false)
        .into_iter()
        .map(|said| format!("Note: {said}"))
        .collect()
}

/// What [`lost_fills_said`] says, cut down to fit the status bar.
fn left_out(
    format: &str,
    model: &locus_export::ExportModel,
    keep: Option<&std::collections::BTreeSet<locus_doc::EntityId>>,
) -> Option<LeftOut> {
    let said = lost_fills_said(format, model, keep, true);
    if said.is_empty() {
        return None;
    }
    let full = said.join(" ");
    let lost = model.lost_fills(keep);
    if lost.is_empty() {
        let short = "Halftone left out of the file.".to_owned();
        return Some(LeftOut {
            short,
            name: None,
            full,
        });
    }
    let one = match lost.as_slice() {
        [(id, _)] => model.layers.iter().find(|l| l.id == *id),
        _ => None,
    };
    let (short, name) = match one {
        Some(l) => (
            format!(
                "Colour left out: {} is {}, not Draw.",
                l.name,
                l.operation.kind().name()
            ),
            Some(l.name.clone()),
        ),
        None => (
            format!("Colour left out on {} layers that aren't Draw.", lost.len()),
            None,
        ),
    };
    Some(LeftOut { short, name, full })
}

/// The sentences of [`lost_fill_notes`], also said after an export made with
/// no window (#889): `written`, the file exists, so it doesn't rather than
/// won't.
fn lost_fills_said(
    format: &str,
    model: &locus_export::ExportModel,
    keep: Option<&std::collections::BTreeSet<locus_doc::EntityId>>,
    written: bool,
) -> Vec<String> {
    let mut said = halftones_said(format, model, keep, written);
    // DXF and HPGL hold lines only, so Draw wouldn't keep a colour there.
    if !matches!(format, "svg" | "pdf" | "png") {
        return said;
    }
    let colours = model.lost_fills(keep).into_iter().filter_map(|(id, n)| {
        let l = model.layers.iter().find(|l| l.id == id)?;
        let (areas, their) = if n == 1 {
            ("coloured area", "its colour")
        } else {
            ("coloured areas", "their colours")
        };
        let have = match (written, n) {
            (false, _) => "won't have",
            (true, 1) => "doesn't have",
            (true, _) => "don't have",
        };
        Some(format!(
            "{n} {areas} on {} {have} {their} in the file, because the layer is {}. To \
                 export a colour, change the layer to Draw.",
            l.name,
            l.operation.kind().name()
        ))
    });
    said.extend(colours);
    said
}

/// One sentence for each layer whose halftones the file won't have (#1043):
/// only SVG, PDF and PNG take them yet.
fn halftones_said(
    format: &str,
    model: &locus_export::ExportModel,
    keep: Option<&std::collections::BTreeSet<locus_doc::EntityId>>,
    written: bool,
) -> Vec<String> {
    model
        .lost_halftones(format, keep)
        .into_iter()
        .filter_map(|(id, n)| {
            let l = model.layers.iter().find(|l| l.id == id)?;
            let areas = if n == 1 { "halftone" } else { "halftones" };
            let have = match (written, n) {
                (false, _) => "won't be",
                (true, 1) => "isn't",
                (true, _) => "aren't",
            };
            Some(format!(
                "{n} {areas} on {} {have} in the file. Halftones go out in SVG, PDF and PNG \
                 only, and not with a machine chosen.",
                l.name
            ))
        })
        .collect()
}

/// "Gradients as" in the export dialog (#649): true when the choice changed.
fn gradients_options(
    ui: &mut egui::Ui,
    mode: &mut locus_export::GradientsAs,
    unhatched: usize,
) -> bool {
    use locus_export::GradientsAs;
    let before = *mode;
    ui.separator();
    ui.horizontal(|ui| {
        ui.label("Gradients as");
        ui.radio_value(mode, GradientsAs::Gradient, "Gradient")
            .on_hover_text("Each gradient as its own setting says");
        ui.radio_value(mode, GradientsAs::Lines, "Hatch lines")
            .on_hover_text(
                "The lines a plotter or laser would draw, from each gradient's own hatch settings",
            );
        ui.radio_value(mode, GradientsAs::Both, "Both")
            .on_hover_text("The gradient with its hatch lines over it");
    });
    if *mode != GradientsAs::Gradient && unhatched > 0 {
        ui.weak(locus_export::no_hatch_settings_note(unhatched));
    }
    *mode != before
}

/// PNG settings in the export dialog (#332): resolution as DPI or pixel
/// width, background, selection only, and the size that results.
fn png_options(
    ui: &mut egui::Ui,
    png: &mut locus_export::PngOptions,
    selection_only: &mut bool,
    model: &locus_export::ExportModel,
    selected: usize,
) {
    use locus_export::{Background, Resolution};
    ui.separator();
    ui.strong("PNG image");
    egui::Grid::new("png-options")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Resolution");
            ui.horizontal(|ui| {
                let mut by_dpi = matches!(png.resolution, Resolution::Dpi(_));
                if ui.radio_value(&mut by_dpi, true, "DPI").clicked() {
                    png.resolution = Resolution::Dpi(locus_export::png::DEFAULT_DPI);
                }
                if ui.radio_value(&mut by_dpi, false, "Width").clicked()
                    && !matches!(png.resolution, Resolution::Width(_))
                {
                    png.resolution = Resolution::Width(2000);
                }
                match &mut png.resolution {
                    Resolution::Dpi(d) => {
                        ui.add(
                            egui::DragValue::new(d)
                                .range(10.0..=4800.0)
                                .speed(1.0)
                                .suffix(" dpi"),
                        );
                    }
                    Resolution::Width(w) => {
                        ui.add(
                            egui::DragValue::new(w)
                                .range(1..=locus_export::png::MAX_SIDE)
                                .suffix(" px"),
                        );
                    }
                }
            });
            ui.end_row();
            ui.label("Background");
            ui.horizontal(|ui| {
                ui.radio_value(&mut png.background, Background::Transparent, "Transparent");
                ui.radio_value(&mut png.background, Background::White, "White");
            });
            ui.end_row();
        });
    if selected == 0 {
        *selection_only = false;
    }
    ui.add_enabled(
        selected > 0,
        crate::theme::Checkbox::new(
            selection_only,
            format!("Selection only ({selected} selected)"),
        ),
    )
    .on_disabled_hover_text("Select something to export just that");
    // The image size, or why it can't be made (the Export button explains too).
    if let Some((_, b)) = model.page() {
        let m = 2.0 * locus_export::png::MARGIN_MM;
        match png.size(b.width() + m, b.height() + m) {
            Ok((w, h)) if !*selection_only => {
                ui.weak(format!("{w} × {h} px"));
            }
            Ok(_) => {
                ui.weak("Size follows the selection");
            }
            Err(e) => {
                ui.colored_label(ui.visuals().error_fg_color, e.to_string());
            }
        }
    }
}

/// The profile combo, import / save buttons and a one-line summary. A change
/// is remembered in the document (one undoable `SetProfile`, SPEC §7, #238).
#[allow(clippy::too_many_arguments)]
fn profile_picker(
    ui: &mut egui::Ui,
    panel: &mut ExportPanel,
    canvas: &mut AppState,
    settings: &mut Settings,
    exporters: &locus_export::Registry,
    error: &mut Option<String>,
    manager: &mut profiles::Manager,
    back: bool,
) {
    let all = profiles::all(settings);
    let mut chosen: Option<String> = None;
    // The question a pick can ask has been answered (#854).
    let back = back && std::mem::take(&mut panel.to_machine);
    ui.horizontal(|ui| {
        ui.label("Machine");
        let current = panel.profile.as_ref().map_or("None", |p| p.name.as_str());
        let list = crate::theme::pick_one(
            crate::theme::FitsWindow::fits(egui::ComboBox::from_id_salt("export-profile"), ui)
                .selected_text(current.to_owned())
                .width(320.0),
            ui,
            |ui| {
                for p in &all {
                    let on = panel.profile.as_ref().is_some_and(|q| q.id == p.id);
                    if ui.selectable_label(on, &p.name).clicked() {
                        chosen = Some(p.id.clone());
                    }
                }
            },
        );
        if back {
            list.response.request_focus();
        }
    });
    if let Some(p) = &panel.profile {
        // Rounded: an inch bed is 304.8 mm, not 304.79999999999995.
        ui.weak(crate::views::machine_profile::summary(p));
        if exporters.get(&p.format).is_none() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "The {} exporter is not installed; install its plugin to export.",
                    p.format
                ),
            );
        }
    }
    ui.horizontal(|ui| {
        if ui.button("Import profile…").clicked() {
            match import_profile_dialog(settings) {
                Ok(Some(id)) => chosen = Some(id),
                Ok(None) => {}
                Err(msg) => *error = Some(msg),
            }
        }
        if ui.button("Manage…").clicked() {
            manager.open(panel.profile.as_ref().map(|p| p.id.as_str()));
        }
        if ui
            .add_enabled(panel.profile.is_some(), egui::Button::new("Save profile…"))
            .clicked()
            && let Some(p) = &panel.profile
            && let Err(msg) = save_profile_dialog(p)
        {
            *error = Some(msg);
        }
    });
    ui.separator();
    if let Some(id) = chosen
        && let Some(p) = locus_export::profile::find(&id, &settings.library.machines)
    {
        // One undoable SetProfile; layers are only offered an update (#419).
        if !canvas.choose_profile(Some(id), settings) {
            *error = Some(format!(
                "Could not select the profile: {}.",
                canvas.doc.notice.clone().unwrap_or_default()
            ));
        }
        panel.format.clone_from(&p.format);
        panel.profile = Some(p);
        panel.to_machine = true;
        ui.ctx().request_repaint();
    }
}

/// The folder a per-layer export goes into.
#[cfg(not(target_arch = "wasm32"))]
fn layers_folder() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if let Some(dir) = background::FOLDER.with_borrow(|f| f.as_ref().map(|f| f.0.clone())) {
        return Some(dir);
    }
    crate::owner::file_dialog()
        .set_title("Export each layer to a folder")
        .pick_folder()
}

/// Asks before files in that folder are replaced.
#[cfg(not(target_arch = "wasm32"))]
fn replace_files(existing: &[&str]) -> bool {
    #[cfg(test)]
    if let Some((_, answer)) = background::FOLDER.take() {
        return answer;
    }
    let answer = crate::owner::message_dialog()
        .set_level(rfd::MessageLevel::Warning)
        .set_title("Replace existing files?")
        .set_description(format!(
            "{} of these files already exist in that folder and will be replaced:\n{}",
            existing.len(),
            existing.join("\n")
        ))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show();
    answer == rfd::MessageDialogResult::Yes
}

#[cfg(not(target_arch = "wasm32"))]
fn import_profile_dialog(settings: &mut Settings) -> Result<Option<String>, String> {
    let Some(path) = crate::owner::file_dialog()
        .add_filter("Machine profile", &["json"])
        .pick_file()
    else {
        return Ok(None);
    };
    let io = |e: std::io::Error| format!("Could not read the file ({}).", e.kind());
    let len = std::fs::metadata(&path).map_err(io)?.len();
    if len > locus_export::profile::MAX_PROFILE_JSON_BYTES as u64 {
        return Err("The profile file is too large.".to_owned());
    }
    let text = std::fs::read_to_string(&path).map_err(io)?;
    profiles::import(&text, settings).map(Some)
}

#[cfg(not(target_arch = "wasm32"))]
fn save_profile_dialog(p: &MachineProfile) -> Result<(), String> {
    let text = p.to_json().ok_or("Could not save the profile.")?;
    let Some(path) = pick_save(&format!("{}.json", p.id), "json", "Machine profile") else {
        return Ok(());
    };
    write_atomic(&path, text.as_bytes())
}

// The browser has no synchronous file picker: the export panel's import
// says so; the profile manager imports asynchronously (`Web::pick_profile`).
#[cfg(target_arch = "wasm32")]
fn import_profile_dialog(_: &mut Settings) -> Result<Option<String>, String> {
    Err("In the browser, import a profile from File ▸ Machine profiles….".to_owned())
}

#[cfg(target_arch = "wasm32")]
fn save_profile_dialog(p: &MachineProfile) -> Result<(), String> {
    let text = p.to_json().ok_or("Could not save the profile.")?;
    web::Web::download(
        &format!("{}.json", p.id),
        text.as_bytes(),
        "application/json",
    );
    Ok(())
}

fn open_shortcut() -> egui::KeyboardShortcut {
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::O)
}

fn strip_ext(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// Another Locus, started to open `copy`, on the same data folder.
#[cfg(not(target_arch = "wasm32"))]
fn new_window(copy: &Path) -> std::io::Result<()> {
    let mut locus = std::process::Command::new(std::env::current_exe()?);
    if let Some(dir) = crate::data_dir::chosen() {
        locus.arg(crate::data_dir::FLAG).arg(dir);
    }
    locus.arg(recovery::FLAG).arg(copy).spawn().map(drop)
}

/// Most recent first, no duplicates, capped.
#[cfg(not(target_arch = "wasm32"))]
fn push_recent(list: &mut Vec<PathBuf>, path: PathBuf) {
    list.retain(|p| p != &path);
    list.insert(0, path);
    list.truncate(MAX_RECENT);
}

// ── Platform I/O ────────────────────────────────────────────────────────

#[cfg(not(target_arch = "wasm32"))]
fn pick_open(folder: Option<&Path>) -> Option<PathBuf> {
    let mut dialog = crate::owner::file_dialog();
    if let Some(folder) = folder {
        dialog = dialog.set_directory(folder);
    }
    dialog.add_filter(FILTER, &open_extensions()).pick_file()
}

/// The file windows' name for drawings (§10).
#[cfg(not(target_arch = "wasm32"))]
const FILTER: &str = "Locus drawing";

/// Open's filter: both endings. Linux file windows match capitals exactly.
#[cfg(not(target_arch = "wasm32"))]
fn open_extensions() -> Vec<String> {
    let mut all: Vec<String> = locus_doc::file::EXTENSIONS
        .iter()
        .map(|&e| e.to_owned())
        .collect();
    if cfg!(target_os = "linux") {
        all.extend(locus_doc::file::EXTENSIONS.map(str::to_ascii_uppercase));
    }
    all
}

/// Save for a drawing: `.lcs` unless another ending is typed or chosen. The
/// first choice lists both, so a typed `.locus` is left as it is.
#[cfg(not(target_arch = "wasm32"))]
fn pick_save_drawing(folder: Option<&Path>, name: &str) -> Option<PathBuf> {
    let mut dialog = crate::owner::file_dialog();
    if let Some(folder) = folder {
        dialog = dialog.set_directory(folder);
    }
    let path = dialog
        .add_filter(FILTER, &locus_doc::file::EXTENSIONS)
        .add_filter(
            "Locus drawing, .locus ending",
            &locus_doc::file::EXTENSIONS[1..],
        )
        .set_file_name(name)
        .save_file()?;
    Some(with_ending(path, locus_doc::file::EXTENSION))
}

/// A name typed with no ending gets `ext`; some platforms don't add it.
#[cfg(not(target_arch = "wasm32"))]
fn with_ending(path: PathBuf, ext: &str) -> PathBuf {
    if path.extension().is_none() {
        path.with_extension(ext)
    } else {
        path
    }
}

/// What Save As offers for the drawing called `name`.
#[cfg(not(target_arch = "wasm32"))]
fn save_as_name(name: &str) -> String {
    let path = Path::new(name);
    if locus_doc::file::is_drawing(path) {
        path.with_extension(locus_doc::file::EXTENSION)
            .to_string_lossy()
            .into_owned()
    } else {
        name.to_owned()
    }
}

/// The name of a drawing never saved.
fn untitled() -> String {
    format!("untitled.{}", locus_doc::file::EXTENSION)
}

#[cfg(not(target_arch = "wasm32"))]
fn pick_save(name: &str, ext: &str, filter: &str) -> Option<PathBuf> {
    pick_save_in(None, name, ext, filter)
}

/// [`pick_save`], with the dialog starting in `folder`.
#[cfg(not(target_arch = "wasm32"))]
fn pick_save_in(folder: Option<&Path>, name: &str, ext: &str, filter: &str) -> Option<PathBuf> {
    let mut dialog = crate::owner::file_dialog();
    if let Some(folder) = folder {
        dialog = dialog.set_directory(folder);
    }
    let path = dialog
        .add_filter(filter, &[ext])
        .set_file_name(name)
        .save_file()?;
    Some(with_ending(path, ext))
}

/// The one line said after an insert: whatever was changed on the way in,
/// or nothing.
fn insert_line(
    notes: Option<&locus_doc::insert::InsertNotes>,
    note: Option<String>,
) -> Option<String> {
    let count = |n: usize, one: &str, many: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {many}")),
    };
    let mut parts = Vec::new();
    if let Some(n) = notes {
        parts.extend(count(n.renamed_layers, "layer renamed", "layers renamed"));
        for (old, new) in n.renamed_parameters.iter().take(3) {
            parts.push(format!("parameter {old} is now {new}"));
        }
        parts.extend(count(
            n.renamed_parameters.len().saturating_sub(3),
            "more parameter renamed",
            "more parameters renamed",
        ));
        parts.extend(count(n.renamed_brushes, "brush renamed", "brushes renamed"));
        parts.extend(count(n.fixed_points, "fixed point", "fixed points"));
        if n.other_machine {
            parts.push("this drawing's machine is kept".to_owned());
        }
        if n.layers_interact_differs {
            parts.push("layers cut each other as set here".to_owned());
        }
        if n.keep_overlaps_differs {
            parts.push("stroke overlaps follow this drawing".to_owned());
        }
    }
    let mut line = (!parts.is_empty()).then(|| format!("Inserted: {}.", parts.join("; ")));
    if let Some(note) = note {
        line = Some(line.map_or_else(|| note.clone(), |l| format!("{l} {note}")));
    }
    line
}

/// Parse drawing text to open it. A picture's SVG that fails the #673
/// checks again (the file is untrusted) is dropped, not the file: the
/// picture shows at normal quality, with a note saying so (#682).
fn parse_document(text: &str) -> Result<(Document, Option<String>), locus_doc::file::FileError> {
    let (doc, dropped) = locus_doc::file::load_with(text, &|svg| {
        locus_import::svg_picture::sharp_source(svg).is_ok()
    })?;
    Ok((doc, blurred_note(dropped)))
}

fn blurred_note(dropped: usize) -> Option<String> {
    match dropped {
        0 => None,
        1 => Some(
            "One reference picture couldn't be kept sharp and will show at normal quality."
                .to_owned(),
        ),
        n => Some(format!(
            "{n} reference pictures couldn't be kept sharp and will show at normal quality."
        )),
    }
}

/// [`read_drawing`] for a recovery copy, whose pictures are beside it
/// (#935).
#[cfg(not(target_arch = "wasm32"))]
fn read_copy(path: &Path) -> Result<open::Read, String> {
    let text = read_text(path)?;
    let (loaded, dropped, missing) = locus_doc::file::load_stored_to_open(
        &text,
        &|svg| locus_import::svg_picture::sharp_source(svg).is_ok(),
        &|name| recovery::picture(path, name),
    )
    .map_err(|e| format!("Could not open the file: {e}."))?;
    Ok(open::Read {
        loaded,
        note: blurred_note(dropped),
        missing,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn lost_note(missing: locus_doc::stored::Missing) -> Option<String> {
    let what = match (missing.pictures, missing.sources) {
        (0, 0) => return None,
        (0, _) => "A picture could only be recovered at normal quality.",
        (1, _) => "A picture could not be recovered.",
        _ => "Some pictures could not be recovered.",
    };
    Some(format!(
        "{what} The rest of the drawing is here, and the recovery copy has been kept."
    ))
}

#[cfg(not(target_arch = "wasm32"))]
fn read_text(path: &Path) -> Result<String, String> {
    let io = |e: std::io::Error| format!("Could not read the file ({}).", e.kind());
    let meta = std::fs::metadata(path).map_err(io)?;
    if meta.len() > locus_doc::file::MAX_FILE_BYTES as u64 {
        return Err("The file is too large to open.".to_owned());
    }
    std::fs::read_to_string(path).map_err(io)
}

/// Read and parse a drawing file, with [`parse_document`]'s note. Messages
/// are safe to show (no paths).
#[cfg(not(target_arch = "wasm32"))]
fn read_document(path: &Path) -> Result<(Document, Option<String>), String> {
    let text = read_text(path)?;
    parse_document(&text).map_err(|e| format!("Could not open the file: {e}."))
}

/// [`read_document`] for opening it.
#[cfg(not(target_arch = "wasm32"))]
fn read_drawing(path: &Path) -> Result<open::Read, String> {
    read_text_in(&read_text(path)?)
}

/// Parse drawing text to open it, as [`parse_document`] does.
fn read_text_in(text: &str) -> Result<open::Read, String> {
    let (loaded, dropped) = locus_doc::file::load_to_open(text, &|svg| {
        locus_import::svg_picture::sharp_source(svg).is_ok()
    })
    .map_err(|e| format!("Could not open the file: {e}."))?;
    Ok(open::Read {
        loaded,
        note: blurred_note(dropped),
        #[cfg(not(target_arch = "wasm32"))]
        missing: locus_doc::stored::Missing::default(),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn write_document(path: &Path, doc: &Document) -> Result<(), String> {
    let text = locus_doc::file::save(doc).map_err(|e| format!("Could not save: {e}."))?;
    write_atomic(path, text.as_bytes())
}

/// Temp file in the same directory, flushed, then renamed over the target, so
/// a failure at any point leaves the existing file untouched (SPEC §10).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let io = |e: std::io::Error| format!("Could not write the file ({}).", e.kind());
    let name = path.file_name().ok_or("Invalid file name.")?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(tmp_name);
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use locus_doc::{Command, Editor, Geom};
    use locus_geom::Vec2;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locus-app-io-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// #965: the open drawing's folder; with no file, the last folder used;
    /// never one that has gone.
    #[test]
    fn open_and_save_as_start_in_the_drawings_folder() {
        let (mine, other) = (scratch("folder-mine"), scratch("folder-other"));
        let mut files = FileIo::new(&egui::Context::default(), None);
        assert_eq!(files.start_folder(), None);
        files.remember(other.join("last.locus"));
        assert_eq!(files.start_folder(), Some(other.clone()));
        files.path = Some(mine.join("open.lcs"));
        assert_eq!(files.start_folder(), Some(mine.clone()));
        // Recovered work: where it was.
        files.was_at = files.path.take();
        assert_eq!(files.start_folder(), Some(mine.clone()));
        std::fs::remove_dir_all(&mine).unwrap();
        assert_eq!(files.start_folder(), Some(other.clone()));
        std::fs::remove_dir_all(&other).unwrap();
        assert_eq!(files.start_folder(), None);
    }

    /// #732: the unsaved mark keeps its answer between changes, so every
    /// way the drawing or the saved copy can change has to ask again. A kept
    /// "not changed" would lose work.
    #[test]
    fn the_kept_unsaved_answer_follows_every_change() {
        let dir = scratch("kept-answer");
        let ctx = egui::Context::default();
        let mut files = FileIo::new(&ctx, None);
        let mut canvas = AppState::default();
        canvas.load(sample());
        files.baseline = canvas.document().clone().into();
        files.path = Some(dir.join("drawing.lcs"));
        // Asked twice, so the second is the kept answer.
        fn ask(files: &FileIo, canvas: &AppState, want: bool, after: &str) {
            assert_eq!(files.dirty(canvas), want, "{after}");
            assert_eq!(files.dirty(canvas), want, "{after}, asked again");
        }
        let point = |canvas: &mut AppState, x| {
            let id = locus_doc::EntityId::new(canvas.document().next_id());
            assert!(canvas.apply_reporting(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, 40.0),
                },
            }));
            id
        };
        ask(&files, &canvas, false, "opening");
        let p = point(&mut canvas, 1.0);
        ask(&files, &canvas, true, "a change");
        assert!(files.save(&canvas, false));
        ask(&files, &canvas, false, "save");
        point(&mut canvas, 2.0);
        ask(&files, &canvas, true, "a change after saving");
        canvas.undo();
        ask(&files, &canvas, false, "undo");
        canvas.redo();
        ask(&files, &canvas, true, "redo");
        canvas.undo();
        ask(&files, &canvas, false, "undo again");

        // A drag still held, then called off.
        let from = canvas.document().point_pos(p).unwrap();
        assert!(canvas.begin_drag(p, from));
        ask(&files, &canvas, false, "a press that hasn't moved");
        canvas
            .doc
            .sketcher
            .drag_to(from + Vec2::new(5.0, 5.0))
            .unwrap();
        ask(&files, &canvas, true, "an open drag");
        canvas.doc.sketcher.cancel_drag();
        ask(&files, &canvas, false, "a cancelled drag");

        // An insert being placed, then taken back as Esc does.
        let inserted = locus_doc::file::save(&sample()).unwrap();
        canvas.begin_place(inserted).unwrap();
        ask(&files, &canvas, true, "placing");
        canvas.cancel_place();
        ask(&files, &canvas, false, "the placing cancelled");

        files.perform(&ctx, &mut canvas, Action::New);
        ask(&files, &canvas, false, "New");
        point(&mut canvas, 3.0);
        ask(&files, &canvas, true, "a change after New");

        files.open_path(&mut canvas, dir.join("drawing.lcs"));
        ask(&files, &canvas, false, "Open");
        point(&mut canvas, 4.0);
        ask(&files, &canvas, true, "a change after Open");
        canvas.undo();
        ask(&files, &canvas, false, "undo after Open");

        // Recovered work is unsaved until it is saved.
        let copy = dir.join("copy.lcs");
        std::fs::write(&copy, locus_doc::file::save(&sample()).unwrap()).unwrap();
        let left = recovery::Leftover {
            copy,
            about: recovery::About {
                name: None,
                path: None,
                written: 0,
            },
            file_is_newer: false,
        };
        assert!(files.recover(&mut canvas, left, None));
        ask(&files, &canvas, true, "a recovery copy");
        files.path = Some(dir.join("kept.lcs"));
        assert!(files.save(&canvas, false));
        ask(&files, &canvas, false, "saving what was recovered");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// #935: a recovery copy that has lost a picture still gives the
    /// drawing, says so, and stays on disk.
    #[test]
    fn a_copy_with_a_lost_picture_is_recovered_and_kept() {
        let dir = scratch("lost-picture");
        std::fs::create_dir_all(&dir).unwrap();
        let mut files = FileIo::new(&egui::Context::default(), None);
        let mut canvas = AppState::default();
        canvas.load(sample());
        let png = {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(8, 8)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        files.image_for_test(&mut canvas, png);
        canvas.accept_place();
        let shapes = canvas.document().entities().iter().count();
        assert_eq!(canvas.document().images().len(), 1);
        // The copy names a picture that is not beside it.
        let copy = dir.join("1-2-0.locus");
        let text = locus_doc::file::save_stored(canvas.document().clone(), &mut |_| {
            Ok("1-2-0-1.pic".to_owned())
        })
        .unwrap();
        std::fs::write(&copy, text).unwrap();
        canvas.load(Document::new());
        assert!(files.recover(&mut canvas, recovery::leftover(copy.clone()), None));
        assert_eq!(canvas.document().entities().iter().count(), shapes);
        assert!(canvas.document().images().is_empty());
        assert!(
            files
                .notice
                .as_deref()
                .unwrap()
                .contains("could not be recovered")
        );
        assert!(copy.exists() && files.handed.contains(&copy));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// #964: undoing or redoing back to what was saved clears the unsaved
    /// dot, and leaving it brings it back.
    #[test]
    fn undo_back_to_the_saved_drawing_is_not_a_change() {
        let dir = scratch("undo-clean");
        let mut files = FileIo::new(&egui::Context::default(), None);
        let mut canvas = AppState::default();
        canvas.load(sample());
        files.baseline = canvas.document().clone().into();
        files.path = Some(dir.join("drawing.lcs"));
        let point = |canvas: &mut AppState, x| {
            canvas.apply_reporting(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, 0.0),
                },
            });
        };
        let undo = |canvas: &mut AppState| canvas.doc.sketcher.undo().unwrap();
        let redo = |canvas: &mut AppState| canvas.doc.sketcher.redo().unwrap();

        point(&mut canvas, 1.0);
        point(&mut canvas, 2.0);
        assert!(files.dirty(&canvas));
        undo(&mut canvas);
        assert!(files.dirty(&canvas));
        undo(&mut canvas);
        assert!(!files.dirty(&canvas), "back at what was opened");
        redo(&mut canvas);
        assert!(files.dirty(&canvas));

        // Saved part way along the history.
        assert!(files.save(&canvas, false));
        assert!(!files.dirty(&canvas));
        redo(&mut canvas);
        assert!(files.dirty(&canvas));
        undo(&mut canvas);
        assert!(!files.dirty(&canvas), "back at what was saved");
        undo(&mut canvas);
        assert!(files.dirty(&canvas), "before the save");
        // A different change from there is not the saved drawing.
        point(&mut canvas, 3.0);
        assert!(files.dirty(&canvas));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn sample() -> Document {
        let mut ed = Editor::new(Document::new());
        ed.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point {
                pos: Vec2::new(1.5, 2.5),
            },
        })
        .unwrap();
        ed.into_document()
    }

    /// One close request through eframe's logic-only path (#819): what runs
    /// while the window is minimised, when `App::ui` doesn't. Returns the
    /// viewport commands the check sent.
    fn logic_close(
        ctx: &egui::Context,
        files: &mut FileIo,
        canvas: &AppState,
    ) -> Vec<egui::ViewportCommand> {
        let mut input = egui::RawInput::default();
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        let out = ctx.run_logic(&input, |c| {
            files.close_requested(c, canvas);
        });
        out.viewport_commands
            .get(&egui::ViewportId::ROOT)
            .cloned()
            .unwrap_or_default()
    }

    /// #712, #819: closing the window with unsaved machine profile edits
    /// asks, as an unsaved document does, though the document is unchanged.
    #[test]
    fn closing_with_unsaved_profile_edits_asks_first() {
        let ctx = egui::Context::default();
        let mut files = FileIo::new(&ctx, None);
        let canvas = AppState::default();
        let mut settings = Settings::default();
        let mut p = profiles::all(&settings)[0].clone();
        p.id = "mine".into();
        settings.library.machines.push(p.clone());
        p.name = "Changed".into();
        files.profiles.edit_for_test(p);
        let cmds = logic_close(&ctx, &mut files, &canvas);
        assert!(matches!(files.pending, Some(Action::Quit)));
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
    }

    /// #819: a dirty document cancels the close, brings the window back from
    /// minimised and asks; a clean one, or one the user already allowed to
    /// close, is left to close.
    #[test]
    fn close_request_in_the_logic_pass_asks_only_when_dirty() {
        let ctx = egui::Context::default();
        let canvas = AppState::default();
        let mut files = FileIo::new(&ctx, None);
        files.baseline = canvas.document().clone().into(); // clean
        let cmds = logic_close(&ctx, &mut files, &canvas);
        assert!(files.pending.is_none(), "a clean document closes");
        assert!(!cmds.contains(&egui::ViewportCommand::CancelClose));

        files.baseline = sample().into(); // differs from the canvas: unsaved changes
        let cmds = logic_close(&ctx, &mut files, &canvas);
        assert!(matches!(files.pending, Some(Action::Quit)));
        for c in [
            egui::ViewportCommand::CancelClose,
            egui::ViewportCommand::Minimized(false),
            egui::ViewportCommand::Focus,
        ] {
            assert!(cmds.contains(&c), "missing {c:?}");
        }

        let mut files = FileIo::new(&ctx, None);
        files.baseline = sample().into();
        files.allow_close = true;
        let cmds = logic_close(&ctx, &mut files, &canvas);
        assert!(files.pending.is_none());
        assert!(!cmds.contains(&egui::ViewportCommand::CancelClose));
    }

    #[test]
    fn save_then_open_round_trips() {
        let dir = scratch("rt");
        let path = dir.join("a.locus");
        let doc = sample();
        write_document(&path, &doc).unwrap();
        assert_eq!(read_document(&path).unwrap().0, doc);
        // No temp files left behind.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn save_replaces_existing_file() {
        let dir = scratch("replace");
        let path = dir.join("a.locus");
        write_document(&path, &Document::new()).unwrap();
        let doc = sample();
        write_document(&path, &doc).unwrap();
        assert_eq!(read_document(&path).unwrap().0, doc);
    }

    #[test]
    fn failed_save_leaves_target_and_directory_clean() {
        let dir = scratch("fail");
        // A non-empty directory in the target's place makes the final rename fail.
        let target = dir.join("a.locus");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep"), b"x").unwrap();
        let err = write_document(&target, &sample()).unwrap_err();
        assert!(err.starts_with("Could not write"), "{err}");
        assert!(target.join("keep").exists());
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            1,
            "temp file leaked"
        );
    }

    #[test]
    fn save_into_missing_directory_fails_cleanly() {
        let dir = scratch("nodir");
        let err = write_document(&dir.join("nope").join("a.locus"), &sample()).unwrap_err();
        assert!(err.starts_with("Could not write"));
    }

    #[test]
    fn bad_files_report_an_error_without_paths() {
        let dir = scratch("bad");
        let path = dir.join("secret-name.locus");
        std::fs::write(&path, "garbage").unwrap();
        let err = read_document(&path).unwrap_err();
        assert!(err.starts_with("Could not open the file"));
        assert!(!err.contains("secret-name"));
        let err = read_document(&dir.join("missing-name.locus")).unwrap_err();
        assert!(err.starts_with("Could not read"));
        assert!(!err.contains("missing-name"));
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(read_document(&path).is_err());
    }

    #[test]
    fn recent_files_are_mru_unique_and_capped() {
        let mut r = Vec::new();
        for i in 0..15 {
            push_recent(&mut r, PathBuf::from(format!("f{i}")));
        }
        assert_eq!(r.len(), MAX_RECENT);
        assert_eq!(r[0], PathBuf::from("f14"));
        push_recent(&mut r, PathBuf::from("f10"));
        assert_eq!(r[0], PathBuf::from("f10"));
        assert_eq!(r.iter().filter(|p| p.as_os_str() == "f10").count(), 1);
    }

    /// #642: a finished save is said once; a failed one is an error and
    /// says nothing was saved.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_save_says_so_once_and_a_failed_save_does_not() {
        let dir = scratch("said");
        let mut canvas = AppState::default();
        canvas.load(sample());
        let mut files = FileIo::new(&egui::Context::default(), None);
        files.path = Some(dir.join("a.locus"));
        assert!(files.save(&canvas, false));
        assert_eq!(files.take_done().as_deref(), Some("Saved"));
        assert_eq!(files.take_done(), None, "said once");
        files.path = Some(dir.join("missing").join("a.locus"));
        assert!(!files.save(&canvas, false));
        assert_eq!(files.take_done(), None);
        assert!(files.error.is_some());
    }

    /// #943: saving a drawing opened from a `.locus` file writes that file and
    /// no other; only Save As offers the new ending.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_locus_drawing_saved_again_stays_one_file() {
        let dir = scratch("endings");
        let old = dir.join("plate.locus");
        write_document(&old, &sample()).unwrap();
        let mut canvas = AppState::default();
        let mut files = FileIo::new(&egui::Context::default(), None);
        files.open_path(&mut canvas, old.clone());
        assert!(files.save(&canvas, false));
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["plate.locus"]);
        assert_eq!(files.path.as_deref(), Some(old.as_path()));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_drawing_is_named_lcs_unless_another_ending_is_typed() {
        assert_eq!(untitled(), "untitled.lcs");
        assert_eq!(save_as_name("plate.locus"), "plate.lcs");
        assert_eq!(save_as_name("Plate.LOCUS"), "Plate.lcs");
        assert_eq!(save_as_name("plate.lcs"), "plate.lcs");
        assert_eq!(save_as_name("plate.v2"), "plate.v2");
        for (typed, saved) in [
            ("plate", "plate.lcs"),
            ("plate.locus", "plate.locus"),
            ("plate.lcs", "plate.lcs"),
        ] {
            assert_eq!(with_ending(typed.into(), "lcs"), PathBuf::from(saved));
        }
        let open = open_extensions();
        assert!(open.iter().any(|e| e == "lcs") && open.iter().any(|e| e == "locus"));
    }

    /// #942: what came in is selected, one line says what changed, and a
    /// drawing that can't be used leaves this one as it was.
    #[test]
    fn an_inserted_drawing_is_selected_and_said_in_one_line() {
        let ctx = egui::Context::default();
        let mut files = FileIo::new(&ctx, None);
        let mut canvas = AppState::default();
        canvas.load(sample());
        let before = canvas.document().entities().len();
        files.insert_drawing(&mut canvas, &sample(), None);
        let added = canvas.document().entities().len() - before;
        assert_eq!(added, sample().entities().len());
        assert_eq!(canvas.selection.items.len(), added);
        assert!(files.error.is_none());
        let said = canvas.doc.notice.clone().expect("the rename is said");
        assert!(said.starts_with("Inserted: "), "{said}");
        assert!(!said.contains('\n'), "{said}");
        canvas.undo();
        assert_eq!(canvas.document().entities().len(), before);

        let held = canvas.document().clone();
        files.insert_drawing(&mut canvas, &Document::new(), None);
        assert_eq!(*canvas.document(), held);
        let error = files.error.take().expect("the refusal is shown");
        assert!(
            error.starts_with("Could not insert the drawing:"),
            "{error}"
        );
    }

    /// #954, #984: an SVG is placed by the user, taken in as a reference or
    /// inserted as a picture.
    #[test]
    fn a_vector_reference_is_placed_and_a_picture_is_not() {
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='40mm' height='20mm' \
            viewBox='0 0 40 20'><rect x='1' y='1' width='30' height='12' \
            fill='none' stroke='black'/></svg>";
        let ctx = egui::Context::default();
        for (kind, placed) in [(Insert::Svg, true), (Insert::Image, true)] {
            let mut files = FileIo::new(&ctx, None);
            let mut canvas = AppState::default();
            canvas.load(sample());
            files.reference_kind = kind;
            files.take_reference(&mut canvas, "t.svg".to_owned(), svg.to_vec());
            assert!(files.error.is_none(), "{:?}", files.error);
            assert!(files.reference_notice.is_some());
            assert_eq!(canvas.tools.placing.is_some(), placed, "{kind:?}");
            // #983: a picture says so, and names the way to get lines.
            let said = files.reference_notice.as_deref().unwrap_or_default();
            assert_eq!(
                said.contains("use Insert SVG"),
                kind == Insert::Image,
                "{said}"
            );
            canvas.undo();
            assert_eq!(canvas.document().layers().len(), sample().layers().len());
        }
    }

    #[test]
    fn nothing_is_said_when_nothing_was_changed() {
        let none = locus_doc::insert::InsertNotes::default();
        assert_eq!(insert_line(Some(&none), None), None);
        let notes = locus_doc::insert::InsertNotes {
            renamed_layers: 2,
            renamed_parameters: vec![("w".to_owned(), "w_2".to_owned())],
            fixed_points: 1,
            other_machine: true,
            ..none
        };
        assert_eq!(
            insert_line(Some(&notes), None).unwrap(),
            "Inserted: 2 layers renamed; parameter w is now w_2; 1 fixed point; this drawing's machine is kept."
        );
    }

    /// #838: an inserted image is centred on the origin, and all of it is on
    /// show: the view moves only if it wasn't already.
    #[test]
    fn an_inserted_image_is_on_the_origin_and_all_on_show() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40mm" height="30mm"><rect width="40" height="30"/></svg>"#;
        let ctx = egui::Context::default();
        let settings = Settings::default();
        let frame = |c: &mut AppState, width: f32| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 600.0),
                )),
                ..egui::RawInput::default()
            };
            let mut status = crate::app::Status::default();
            let _ = ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        };
        // Where the view is moved to before the insert, its zoom, the
        // canvas width after it, and whether the view then stays.
        for (what, to, zoom, after, stays) in [
            ("centred", (0.0, 0.0), 4.0, 800.0, true),
            ("panned", (900.0, -400.0), 4.0, 800.0, false),
            ("panned, still on show", (30.0, 20.0), 4.0, 800.0, true),
            ("zoomed in", (0.0, 0.0), 80.0, 800.0, false),
            ("zoomed out", (0.0, 0.0), 0.5, 800.0, true),
            ("far from the origin", (1e5, 1e5), 4.0, 800.0, false),
            // The Move panel would cover part of it (#984).
            ("narrower after the dialog", (0.0, 0.0), 4.0, 500.0, false),
            ("too narrow after the dialog", (0.0, 0.0), 4.0, 120.0, false),
        ] {
            let mut canvas = AppState::default();
            canvas.load(sample());
            frame(&mut canvas, 800.0);
            canvas.view.auto_fit = false;
            canvas.view.camera.center = locus_geom::Vec2::new(to.0, to.1);
            canvas.view.camera.pt_per_mm = zoom;
            let before = canvas.view.camera;
            let mut files = FileIo::new(&ctx, None);
            files.reference_kind = Insert::Image;
            files.add_reference(&mut canvas, "a.svg", svg);
            frame(&mut canvas, after);
            frame(&mut canvas, after);

            let image = canvas.document().images().values().next().unwrap();
            assert_eq!(image.centre(), locus_geom::Vec2::ZERO, "{what}");
            let rect = canvas.view.rect;
            for corner in image.corners() {
                let at = canvas.view.camera.to_screen(corner, rect);
                assert!(rect.contains(at), "{what}: {at:?} is off {rect:?}");
            }
            assert_eq!(canvas.view.camera == before, stays, "{what}");

            // One undo step, and the view stays where it is.
            let shown = canvas.view.camera;
            canvas.undo();
            frame(&mut canvas, after);
            assert!(canvas.document().images().is_empty(), "{what}");
            assert!(canvas.view.camera == shown, "{what}: undo moved the view");
        }
    }

    /// #698: what the Export window writes for an Engrave Fill layer with a
    /// hidden outline: the hatch, no outline, and a note, not an error.
    /// Through the window's own steps, with a profile and as plain SVG.
    #[test]
    fn the_export_window_engraves_inside_a_hidden_outline() {
        use locus_doc::{EngraveMode, EngraveParams, LayerProps, Operation};
        let settings = Settings::default();
        let mut canvas = AppState::default();
        canvas.load(Document::new());
        let layer = Document::default_layer();
        canvas.apply_reporting(&Command::SetLayerProps {
            id: layer,
            props: LayerProps {
                operation: Some(Operation::Engrave(EngraveParams {
                    mode: EngraveMode::Fill,
                    hatch_spacing: 0.5,
                    ..EngraveParams::default()
                })),
                ..LayerProps::default()
            },
        });
        for geom in [
            Geom::Point {
                pos: Vec2::new(40.0, 40.0),
            },
            Geom::Circle {
                center: locus_doc::EntityId::new(2),
                radius: 5.0,
            },
        ] {
            canvas.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            });
        }
        let circle = canvas
            .document()
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Circle { .. }))
            .map(|(id, _)| id)
            .unwrap();
        let mut written = Vec::new();
        for shown in [true, false] {
            canvas.apply_reporting(&Command::SetStyle {
                entities: vec![circle],
                patch: locus_doc::style::StylePatch {
                    stroke_on: Some(shown),
                    ..Default::default()
                },
            });
            for profile in [None, Some("lightburn")] {
                assert!(
                    canvas.choose_profile(profile.map(Into::into), &settings) || profile.is_none()
                );
                let mut files = FileIo::new(&egui::Context::default(), None);
                files.open_export(&canvas, &settings);
                let panel = files.export.take().expect("the Export window");
                assert_eq!(panel.format, "svg");
                let prepared = files.shown().prepared();
                let notes = prepared.report.counts();
                assert_eq!((notes.errors, notes.notes), (0, usize::from(!shown)));
                let file = files.run_exporter(&panel.format, &prepared).unwrap();
                let svg = String::from_utf8(file.bytes).unwrap();
                assert!(svg.matches("<path").count() > 10, "the hatch: {svg}");
                assert!(!svg.contains("<circle"), "no outline: {svg}");
                written.push(svg);
            }
        }
        // The very file Fill makes of a drawn outline.
        assert_eq!(written[..2], written[2..]);
    }

    /// A sketch with one open line on a Cut layer: one blocking error.
    #[allow(clippy::expect_used)]
    fn open_line_on_a_cut_layer() -> AppState {
        use locus_doc::{Command, Geom, LayerProps, Operation};
        use locus_geom::Vec2;
        let mut canvas = AppState::default();
        let layer = Document::default_layer();
        canvas.apply_reporting(&Command::SetLayerProps {
            id: layer,
            props: LayerProps {
                operation: Some(Operation::Cut(Default::default())),
                ..Default::default()
            },
        });
        // The demo sketch's shapes are closed: add one open line.
        let mut point = |x: f64| {
            canvas.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, 200.0),
                },
            });
            canvas
                .document()
                .entities()
                .iter()
                .find(
                    |(_, e)| matches!(e.geom, Geom::Point { pos } if pos.x == x && pos.y == 200.0),
                )
                .map(|(id, _)| id)
                .expect("the point")
        };
        let (start, end) = (point(200.0), point(230.0));
        canvas.apply_reporting(&Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom: Geom::Line { start, end },
        });
        canvas
    }

    /// #957: the question is asked once, and what was asked about is done
    /// only after a frame without it; a change made in between asks again.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn unsaved_changes_are_asked_about_once() {
        for changed in [false, true] {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut files = FileIo::new(&ctx, None);
            let mut canvas = AppState::default();
            canvas.load(sample());
            let mut settings = Settings::default();
            let dirty = canvas.document().clone();
            let mut frame = |files: &mut FileIo, canvas: &mut AppState, events| {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 900.0),
                    )),
                    events,
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    let ctx = ui.ctx().clone();
                    files.dialogs(&ctx, canvas, &mut settings);
                })
                .cleared()
                .platform_output
                .accesskit_update
                .map_or_else(Vec::new, |u| u.nodes)
            };
            files.request(&ctx, &mut canvas, Action::New);
            let mut nodes = Vec::new();
            for _ in 0..3 {
                nodes = frame(&mut files, &mut canvas, Vec::new());
            }
            let button = named(&nodes, "Don't save").expect("asked").0;
            let click = egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: button,
                data: None,
            });
            frame(&mut files, &mut canvas, vec![click]);
            let next = frame(&mut files, &mut canvas, Vec::new());
            assert!(named(&next, "Don't save").is_none(), "gone first");
            assert_eq!(*canvas.document(), dirty, "not done yet");
            if changed {
                canvas.apply_reporting(&Command::AddEntity {
                    layer: Document::default_layer(),
                    construction: false,
                    style: Default::default(),
                    geom: Geom::Point {
                        pos: Vec2::new(7.0, 7.0),
                    },
                });
            }
            let mut asked = 0;
            for _ in 0..6 {
                let nodes = frame(&mut files, &mut canvas, Vec::new());
                asked += usize::from(named(&nodes, "Don't save").is_some());
            }
            if changed {
                assert!(asked > 0, "asked about the new change");
                assert!(files.pending.is_some());
                assert_ne!(*canvas.document(), Document::new());
            } else {
                assert_eq!(asked, 0, "asked once");
                assert_eq!(*canvas.document(), Document::new());
            }
        }
    }

    /// One frame of the export window; the AccessKit nodes it showed.
    fn export_frame(
        ctx: &egui::Context,
        files: &mut FileIo,
        canvas: &mut AppState,
        events: Vec<egui::Event>,
    ) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
        export_frame_with(ctx, files, canvas, &mut Settings::default(), events)
    }

    fn export_frame_with(
        ctx: &egui::Context,
        files: &mut FileIo,
        canvas: &mut AppState,
        settings: &mut Settings,
        events: Vec<egui::Event>,
    ) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            files.export_panel(&ctx, canvas, settings);
        })
        .cleared()
        .platform_output
        .accesskit_update
        .map_or_else(Vec::new, |u| u.nodes)
    }

    /// An Export window on a bed, driven a frame at a time.
    struct Preview {
        ctx: egui::Context,
        files: FileIo,
        canvas: AppState,
        settings: Settings,
        nodes: Vec<(egui::accesskit::NodeId, egui::accesskit::Node)>,
    }

    impl Preview {
        fn frame(&mut self, events: Vec<egui::Event>) {
            self.nodes = export_frame_with(
                &self.ctx,
                &mut self.files,
                &mut self.canvas,
                &mut self.settings,
                events,
            );
        }

        fn settle(&mut self) {
            for _ in 0..24 {
                self.frame(Vec::new());
            }
        }

        fn press(&mut self, label: &str) {
            let id = named(&self.nodes, label).expect(label).0;
            self.frame(vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: id,
                    data: None,
                },
            )]);
            self.settle();
        }

        /// The preview's paths were made `made` times in all, and are the
        /// paths of the model in the window now.
        #[track_caller]
        fn check(&self, made: usize, after: &str) {
            assert_eq!(shown::BUILT.get(), made, "{after}");
            assert!(self.files.export.is_some(), "open");
            let drawn = |paths: &[crate::views::canvas::MachinePath]| {
                paths
                    .iter()
                    .map(|p| (p.points.clone(), p.kind, p.hatch, p.band.to_bits()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                drawn(self.files.shown().paths()),
                drawn(&crate::views::canvas::machine_paths(
                    &self.files.shown().model
                )),
                "{after}"
            );
            assert_eq!(shown::BUILT.get(), made, "{after}: asking makes none");
        }
    }

    /// #837: what the window shows is what preparing afresh would make,
    /// whatever changed, and Export… writes that even when nothing has had
    /// the chance to show it.
    #[test]
    fn export_prepares_again_after_any_change() {
        let mut settings = Settings::default();
        let ctx = egui::Context::default();
        let mut canvas = open_line_on_a_cut_layer();
        assert!(canvas.choose_profile(Some("lightburn".into()), &settings));
        canvas.view.profile_offer = None;
        let mut files = FileIo::new(&ctx, None);
        files.begin_profile_export(&canvas, &settings);
        // How many times the next frame prepared, checking what it shows.
        #[track_caller]
        fn frame(
            ctx: &egui::Context,
            files: &mut FileIo,
            canvas: &mut AppState,
            settings: &mut Settings,
        ) -> usize {
            let before = PREPARED.get();
            // Long enough for the drawing to count as still.
            for _ in 0..25 {
                export_frame_with(ctx, files, canvas, settings, Vec::new());
            }
            let made = PREPARED.get() - before;
            let panel = files.export.as_ref().expect("open");
            let fresh = prepare_as(
                canvas.document(),
                panel.fixed,
                panel.profile.as_ref(),
                &panel.format,
                settings.export_gradients,
            );
            assert_eq!(*files.shown().prepared(), fresh);
            made
        }
        macro_rules! made {
            () => {
                frame(&ctx, &mut files, &mut canvas, &mut settings)
            };
        }
        assert_eq!(made!(), 0, "nothing changed");

        let add = Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point {
                pos: Vec2::new(70.0, 70.0),
            },
        };
        canvas.apply_reporting(&add);
        assert_eq!(made!(), 1, "an edit");
        canvas.undo();
        assert_eq!(made!(), 1, "undo");
        canvas.redo();
        assert_eq!(made!(), 1, "redo");
        // An AI client's edit is a command like any other.
        canvas.apply(&add).expect("applied");
        assert_eq!(made!(), 1, "an AI edit");
        canvas.load(Document::new());
        assert_eq!(made!(), 1, "another file");

        let profile = files.export.as_mut().and_then(|p| p.profile.as_mut());
        profile.expect("a machine").name.push('!');
        assert_eq!(made!(), 1, "an edited machine");
        files.export.as_mut().expect("open").fixed = true;
        assert_eq!(made!(), 1, "auto-fixes");
        settings.export_gradients = locus_export::GradientsAs::Lines;
        assert_eq!(made!(), 1, "gradients");
        files.export.as_mut().expect("open").format = "dxf".to_owned();
        assert_eq!(made!(), 1, "a format without the gradient option");

        // Changed behind the canvas's back, so no frame has seen it: Export…
        // still compares the drawing itself.
        canvas.load(open_line_on_a_cut_layer().document().clone());
        made!();
        canvas.doc.sketcher.apply(&add).expect("applied");
        assert!(
            files
                .shown()
                .from
                .as_ref()
                .is_some_and(|f| *f.doc != *canvas.document())
        );
        let before = PREPARED.get();
        files.background.forget_changed(&canvas, true);
        assert!(files.background.kept.is_none(), "asked surely, it is seen");
        for _ in 0..25 {
            export_frame_with(&ctx, &mut files, &mut canvas, &mut settings, Vec::new());
        }
        assert_eq!(PREPARED.get() - before, 1);
        made!();
    }

    /// #1045: the Export window's box picks the PDF writer; other formats
    /// are untouched.
    #[test]
    fn the_pdf_compression_setting_picks_the_writer() {
        let files = FileIo::new(&egui::Context::default(), None);
        let mut settings = Settings::default();
        assert!(settings.export_pdf_compress, "ticked to start with");
        let model = locus_export::ExportModel::default();
        for compress in [true, false] {
            settings.export_pdf_compress = compress;
            let made = files.writer("pdf", &settings).unwrap();
            let want = if compress {
                locus_export::to_pdf_model_compressed(&model)
            } else {
                locus_export::to_pdf_model(&model)
            };
            assert_eq!(made.export(&model).unwrap().bytes, want);
            let svg = files.writer("svg", &settings).unwrap();
            assert_eq!(
                svg.export(&model).unwrap().bytes,
                locus_export::to_svg_model(&model)
            );
        }
    }

    /// #889: the Export window says how many coloured areas, on which
    /// layer, a file won't have; its labels can be reached and read.
    #[test]
    fn the_export_window_notes_colours_the_file_will_not_have() {
        use locus_doc::region_fill::RegionFill;
        use locus_doc::{LayerProps, OperationKind};
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut canvas = AppState::untitled();
        let layer = Document::default_layer();
        canvas.apply_reporting(&Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom: Geom::Point {
                pos: Vec2::new(10.0, 10.0),
            },
        });
        let center = canvas
            .document()
            .entities()
            .iter()
            .map(|(id, _)| id)
            .max()
            .unwrap();
        canvas.apply_reporting(&Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom: Geom::Circle {
                center,
                radius: 5.0,
            },
        });
        let regions = canvas.regions().iter().map(|r| r.key.clone()).collect();
        canvas.apply_reporting(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill::colour([200, 0, 0])),
        });
        let name = canvas.document().layer(layer).unwrap().name.clone();
        let props = LayerProps {
            operation: Some(OperationKind::Cut.default_operation()),
            ..Default::default()
        };
        canvas.apply_reporting(&Command::SetLayerProps { id: layer, props });
        let expected = format!(
            "Note: 1 coloured area on {name} won't have its colour in the file, because the \
             layer is Cut. To export a colour, change the layer to Draw."
        );
        let model = locus_export::collect(canvas.document());
        for format in ["svg", "pdf", "png"] {
            assert_eq!(
                lost_fill_notes(format, &model, None),
                vec![expected.clone()]
            );
        }
        for format in ["dxf", "hpgl"] {
            assert!(lost_fill_notes(format, &model, None).is_empty());
        }
        let settings = Settings::default();
        let mut files = FileIo::new(&ctx, None);
        files.open_export(&canvas, &settings);
        let mut w = Preview {
            ctx,
            files,
            canvas,
            settings,
            nodes: Vec::new(),
        };
        w.settle();
        w.settle();
        assert!(
            w.nodes.iter().any(|(_, n)| {
                n.value() == Some(expected.as_str()) || n.label() == Some(expected.as_str())
            }),
            "the note is read out"
        );
        // #893: drawn in the theme's blue.
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 900.0),
            )),
            ..Default::default()
        };
        let out = w
            .ctx
            .run_ui(input, |ui| {
                let ctx = ui.ctx().clone();
                w.files.export_panel(&ctx, &mut w.canvas, &mut w.settings);
            })
            .cleared();
        let colours: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.text() == expected => {
                    Some(t.galley.job.sections[0].format.color)
                }
                _ => None,
            })
            .collect();
        let tokens = if w.ctx.global_style().visuals.dark_mode {
            crate::theme::DARK
        } else {
            crate::theme::LIGHT
        };
        assert_eq!(colours, vec![tokens.accent]);
    }

    /// #837: the bed preview's paths are kept with the prepared model, and
    /// every change that prepares it again makes them again, once.
    #[test]
    fn the_preview_is_made_again_only_when_the_model_changes() {
        use locus_doc::gradient::Gradient;
        use locus_doc::region_fill::RegionFill;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut canvas = AppState::default();
        let layer = Document::default_layer();
        // A line drawn twice, for the auto-fixes; a circle with a gradient,
        // for the gradient option.
        let line = |start, end| Geom::Line {
            start: locus_doc::EntityId::new(start),
            end: locus_doc::EntityId::new(end),
        };
        let point = |x, y| Geom::Point {
            pos: Vec2::new(x, y),
        };
        for geom in [
            point(10.0, 10.0),
            point(30.0, 10.0),
            line(1, 2),
            point(10.0, 10.0),
            point(30.0, 10.0),
            line(4, 5),
            point(40.0, 40.0),
        ] {
            canvas.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            });
        }
        let centre = canvas
            .document()
            .entities()
            .iter()
            .map(|(id, _)| id)
            .max()
            .unwrap();
        canvas.apply_reporting(&Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom: Geom::Circle {
                center: centre,
                radius: 5.0,
            },
        });
        let regions: Vec<_> = canvas.regions().iter().map(|r| r.key.clone()).collect();
        assert!(!regions.is_empty(), "the circle's region");
        canvas.apply_reporting(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill {
                gradient: Some(Box::new(Gradient::linear_from([200, 0, 0]))),
                ..RegionFill::colour([200, 0, 0])
            }),
        });
        let mut settings = Settings::default();
        let mut mine = profiles::all(&settings)
            .into_iter()
            .find(|p| p.id == "lightburn")
            .unwrap();
        mine.id = "mine".into();
        mine.name = "Mine".into();
        settings.library.machines.push(mine);
        assert!(canvas.choose_profile(Some("lightburn".into()), &settings));
        let mut files = FileIo::new(&ctx, None);
        shown::BUILT.set(0);
        files.begin_profile_export(&canvas, &settings);
        let mut w = Preview {
            ctx,
            files,
            canvas,
            settings,
            nodes: Vec::new(),
        };
        w.settle();
        w.settle();
        w.check(1, "opened, then repainted");

        // Another machine, picked in the window.
        let combo = w
            .nodes
            .iter()
            .find(|(_, n)| n.role() == egui::accesskit::Role::ComboBox)
            .expect("the Machine list")
            .0;
        w.frame(vec![egui::Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: combo,
                data: None,
            },
        )]);
        w.settle();
        w.press("Mine");
        assert_eq!(
            w.files
                .export
                .as_ref()
                .and_then(|p| p.profile.as_ref())
                .map(|p| p.id.as_str()),
            Some("mine")
        );
        w.check(2, "another machine");

        // The machine's bed, edited.
        let bed = w.settings.library.machines[0].bed.as_mut().expect("a bed");
        bed.width_mm += 100.0;
        w.files.profile_edited("mine", &w.settings);
        w.settle();
        w.check(3, "an edited bed");

        // Options.
        w.press("Hatch lines");
        w.check(4, "gradients as hatch lines");
        w.press("Apply auto-fixes");
        w.check(5, "auto-fixes");

        // The job, dragged on the bed: it is prepared again where it lands.
        let rect = w.files.bed_view.rect().expect("the bed is drawn");
        let at = rect.center();
        let to = at + egui::vec2(40.0, -30.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(w.canvas.document().placement(), None);
        w.frame(vec![egui::Event::PointerMoved(at)]);
        w.frame(vec![button(at, true)]);
        w.frame(vec![egui::Event::PointerMoved(to)]);
        w.frame(vec![egui::Event::PointerMoved(to)]);
        w.frame(vec![button(to, false)]);
        w.settle();
        assert!(
            w.canvas.document().placement().is_some(),
            "the drag placed the job"
        );
        w.check(6, "placement");
    }

    fn named<'a>(
        nodes: &'a [(egui::accesskit::NodeId, egui::accesskit::Node)],
        label: &str,
    ) -> Option<&'a (egui::accesskit::NodeId, egui::accesskit::Node)> {
        nodes
            .iter()
            .find(|(_, n)| n.label().is_some_and(|l| l == label))
    }

    /// #809: the tick is what lets an export with errors through, in every
    /// format; it names the number of errors, says what can go wrong, starts
    /// unticked and goes off when the format or the errors change.
    #[test]
    fn export_anyway_is_needed_for_every_format_with_errors() {
        let settings = Settings::default();
        for format in ["svg", "pdf", "dxf", "png"] {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut canvas = open_line_on_a_cut_layer();
            let mut files = FileIo::new(&ctx, None);
            files.begin_export(format, &canvas, &settings);
            let mut nodes = Vec::new();
            for _ in 0..3 {
                nodes = export_frame(&ctx, &mut files, &mut canvas, Vec::new());
            }
            let n = files.shown().report.counts().errors;
            assert!(n > 0, "{format}");
            let plural = if n == 1 { "" } else { "s" };
            let label = format!("Export anyway ({n} error{plural})");
            let id = named(&nodes, &label).expect(format).0;
            assert!(
                named(&nodes, "Open paths won't cut a piece free.").is_some()
                    || nodes
                        .iter()
                        .any(|(_, n)| n.value() == Some("Open paths won't cut a piece free.")),
                "{format}"
            );
            let export = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)]| {
                named(nodes, "Export…").expect("the button").1.is_disabled()
            };
            assert!(export(&nodes), "{format}: blocked without the tick");
            let tick = egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: id,
                data: None,
            });
            export_frame(&ctx, &mut files, &mut canvas, vec![tick]);
            for _ in 0..2 {
                nodes = export_frame(&ctx, &mut files, &mut canvas, Vec::new());
            }
            assert!(!export(&nodes), "{format}: the tick enables Export");
            let prepared = files.shown().prepared();
            assert!(prepared.blocked(), "the error list stays");
            assert!(files.run_exporter(format, &prepared).is_some(), "{format}");

            // Other errors: the tick goes off.
            for i in &mut files.shown_mut().report.issues {
                i.message.push('!');
            }
            export_frame(&ctx, &mut files, &mut canvas, Vec::new());
            assert!(files.export.as_ref().is_some_and(|p| p.accepted.is_none()));

            // Another format: off too.
            let prepared = files.shown().prepared();
            let extra = files.shown().extra.clone();
            let panel = files.export.as_mut().expect("open");
            panel.accepted = Some(Accepted::of(&panel.format, &prepared, &extra));
            panel.format = if format == "svg" { "pdf" } else { "svg" }.to_owned();
            export_frame(&ctx, &mut files, &mut canvas, Vec::new());
            assert!(files.export.as_ref().is_some_and(|p| p.accepted.is_none()));

            // A new window starts unticked.
            files.begin_export(format, &canvas, &settings);
            assert!(files.export.as_ref().is_some_and(|p| p.accepted.is_none()));
        }
    }

    /// Export `format` with no window, as File ▸ Export does, and return
    /// the news. `None` if a window opened or nothing was written.
    fn quick_export(format: &str, canvas: &AppState) -> Option<(String, Option<LeftOut>)> {
        let ctx = egui::Context::default();
        let settings = Settings::default();
        let mut files = FileIo::new(&ctx, None);
        files.begin_export(format, canvas, &settings);
        for _ in 0..1000 {
            if let Some(news) = files.take_done() {
                return Some((news, files.take_left_out()));
            }
            files.advance(canvas, &settings);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        None
    }

    /// A red-filled circle on `layer`, at `x`.
    #[allow(clippy::unwrap_used)]
    fn coloured_circle(canvas: &mut AppState, layer: locus_doc::LayerId, x: f64) {
        use locus_doc::region_fill::RegionFill;
        canvas.apply_reporting(&Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom: Geom::Point {
                pos: Vec2::new(x, 10.0),
            },
        });
        let center = canvas
            .document()
            .entities()
            .iter()
            .map(|(id, _)| id)
            .max()
            .unwrap();
        canvas.apply_reporting(&Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom: Geom::Circle {
                center,
                radius: 5.0,
            },
        });
        let regions = canvas.regions().iter().map(|r| r.key.clone()).collect();
        canvas.apply_reporting(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill::colour([200, 0, 0])),
        });
    }

    /// #889: an export that never showed the window's note says it after the
    /// news, for what was really in the file.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_quick_export_says_which_colours_the_file_does_not_have() {
        use locus_doc::{LayerProps, OperationKind};
        let mut canvas = AppState::untitled();
        let layer = Document::default_layer();
        coloured_circle(&mut canvas, layer, 10.0);
        // What was said: the news, the short line and the full one.
        let said = |format: &str, canvas: &AppState| {
            let (news, left) = quick_export(format, canvas).unwrap();
            assert_eq!(news, format!("Exported {}", format.to_uppercase()));
            left.map(|l| (l.short, l.full))
        };
        // Draw keeps its colour: nothing to add.
        assert_eq!(said("svg", &canvas), None);
        let cut = LayerProps {
            operation: Some(OperationKind::Cut.default_operation()),
            ..Default::default()
        };
        canvas.apply_reporting(&Command::SetLayerProps {
            id: layer,
            props: cut.clone(),
        });
        let one = (
            "Colour left out: Layer 1 is Cut, not Draw.".to_owned(),
            "1 coloured area on Layer 1 doesn't have its colour in the file, because the \
             layer is Cut. To export a colour, change the layer to Draw."
                .to_owned(),
        );
        // A PDF is never quick: it shows the window, which says so (#1045).
        assert_eq!(said("svg", &canvas), Some(one.clone()));
        assert_eq!(said("dxf", &canvas), None);

        // A second layer, Draw: only the Cut one is named.
        canvas.apply_reporting(&Command::AddLayer {
            name: "Second".to_owned(),
            colour: [0, 0, 0],
            operation: locus_doc::Operation::Draw,
        });
        let second = *canvas.document().layer_order().last().unwrap();
        coloured_circle(&mut canvas, second, 40.0);
        assert_eq!(said("svg", &canvas), Some(one.clone()));
        // Both Cut: they are counted, not named.
        canvas.apply_reporting(&Command::SetLayerProps {
            id: second,
            props: cut,
        });
        let both = said("svg", &canvas).unwrap();
        assert_eq!(both.0, "Colour left out on 2 layers that aren't Draw.");
        assert!(both.1.contains("on Layer 1 ") && both.1.contains("on Second "));
        // Left out of the export: not counted.
        canvas.apply_reporting(&Command::SetLayerProps {
            id: layer,
            props: LayerProps {
                export_enabled: Some(false),
                ..Default::default()
            },
        });
        assert_eq!(
            said("svg", &canvas).unwrap().0,
            "Colour left out: Second is Cut, not Draw."
        );
    }

    fn hpgl() -> DeferredFormat {
        DeferredFormat {
            id: "hpgl".to_owned(),
            name: "HPGL".to_owned(),
            extension: "plt".to_owned(),
            mime: "application/vnd.hp-hpgl".to_owned(),
        }
    }

    /// A few frames of the export window, then a click on the control named
    /// `label` and a few more. Returns what the last frame showed.
    #[allow(clippy::expect_used)]
    fn press(
        ctx: &egui::Context,
        files: &mut FileIo,
        canvas: &mut AppState,
        label: &str,
    ) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
        let mut nodes = Vec::new();
        for _ in 0..3 {
            nodes = export_frame(ctx, files, canvas, Vec::new());
        }
        let click = egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Click,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: named(&nodes, label).expect("the control").0,
            data: None,
        });
        export_frame(ctx, files, canvas, vec![click]);
        for _ in 0..2 {
            nodes = export_frame(ctx, files, canvas, Vec::new());
        }
        nodes
    }

    /// A line across a filled square on a layer that covers.
    fn a_line_under_a_cover() -> AppState {
        use locus_doc::region_fill::RegionFill;
        use locus_doc::{Command, Geom, LayerProps, OperationKind};
        use locus_geom::Vec2;
        let mut canvas = AppState::default();
        let low = Document::default_layer();
        canvas.apply_reporting(&Command::AddLayer {
            name: "Cover".to_owned(),
            colour: [0, 0, 0],
            operation: OperationKind::Draw.default_operation(),
        });
        let top = canvas
            .document()
            .layers()
            .keys()
            .copied()
            .find(|id| *id != low)
            .expect("the new layer");
        let add = |canvas: &mut AppState, layer, geom| {
            let ids = |canvas: &AppState| -> std::collections::BTreeSet<_> {
                let all = canvas.document().entities().iter();
                all.map(|(id, _)| id).collect()
            };
            let before = ids(canvas);
            canvas.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                // See-through, so a plain SVG keeps its hidden ends: an
                // opaque line would stop at the edge.
                style: locus_doc::Style {
                    opacity: 0.5,
                    ..Default::default()
                },
                geom,
            });
            ids(canvas)
                .into_iter()
                .find(|id| !before.contains(id))
                .expect("the new entity")
        };
        // Clear of the demo sketch's shapes.
        let point = |x: f64, y: f64| Geom::Point {
            pos: Vec2::new(x, y),
        };
        let a = add(&mut canvas, low, point(400.0, 410.0));
        let b = add(&mut canvas, low, point(440.0, 410.0));
        add(&mut canvas, low, Geom::Line { start: a, end: b });
        let corners = [
            (410.0, 400.0),
            (430.0, 400.0),
            (430.0, 420.0),
            (410.0, 420.0),
        ]
        .map(|(x, y)| add(&mut canvas, top, point(x, y)));
        for i in 0..4 {
            let side = Geom::Line {
                start: corners[i],
                end: corners[(i + 1) % 4],
            };
            add(&mut canvas, top, side);
        }
        let regions = locus_doc::regions::regions(canvas.document())
            .into_iter()
            .filter(|r| locus_doc::regions::layer_of(canvas.document(), r) == Some(top))
            .map(|r| r.key)
            .collect();
        canvas.apply_reporting(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill::colour([0, 255, 255])),
        });
        canvas.apply_reporting(&Command::SetLayerProps {
            id: top,
            props: LayerProps {
                cover_below: Some(true),
                ..Default::default()
            },
        });
        canvas
    }

    /// #877: the tick box starts unticked beside the note, trims what is
    /// exported and what Machine preview shows, and leaves the drawing and
    /// its history alone.
    #[test]
    fn leaving_out_covered_lines_is_a_choice_that_edits_nothing() {
        const BOX: &str = "Leave out covered lines";
        let settings = Settings::default();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut canvas = a_line_under_a_cover();
        canvas.set_machine_preview(true);
        let mut files = FileIo::new(&ctx, None);
        let drawing = canvas.document().clone();
        let shapes = canvas.view.machine.len();
        assert!(!canvas.view.leave_out_covered, "unticked at first");

        files.open_export(&canvas, &settings);
        let mut nodes = Vec::new();
        for _ in 0..3 {
            nodes = export_frame(&ctx, &mut files, &mut canvas, Vec::new());
        }
        assert!(named(&nodes, BOX).is_some());
        assert_eq!(files.shown().covered, 1);
        let note = "1 covered line will still be drawn";
        let noted = |s: &Prepared| s.report.issues.iter().any(|i| i.message == note);
        assert!(noted(files.shown()));

        press(&ctx, &mut files, &mut canvas, BOX);
        assert!(canvas.view.leave_out_covered);
        assert!(!noted(files.shown()));
        // This SVG has no machine, so it keeps the hidden ends, and says so.
        let kept = "Note: Hidden ends of 1 line stay in this file. Choose your machine to leave \
                    them out.";
        let nodes = export_frame(&ctx, &mut files, &mut canvas, Vec::new());
        assert!(nodes.iter().any(|(_, n)| n.value() == Some(kept)));
        assert_eq!(files.shown().covered, 1, "so the box stays");
        assert_eq!(canvas.view.machine.len(), shapes + 1, "cut in two");
        assert_eq!(canvas.document(), &drawing);

        press(&ctx, &mut files, &mut canvas, BOX);
        assert!(noted(files.shown()));
        assert_eq!(canvas.view.machine.len(), shapes);

        // The preview waits for the window's result rather than preparing
        // the drawing again, and doesn't wait once the window is gone.
        canvas.set_leave_out_covered(true);
        assert!(canvas.view.machine_stale);
        assert_eq!(canvas.view.machine.len(), shapes);
        for _ in 0..3 {
            export_frame(&ctx, &mut files, &mut canvas, Vec::new());
        }
        assert!(!canvas.view.machine_stale);
        assert_eq!(canvas.view.machine.len(), shapes + 1);
        canvas.set_leave_out_covered(false);
        files.close_export();
        export_frame(&ctx, &mut files, &mut canvas, Vec::new());
        assert_eq!(canvas.view.machine.len(), shapes);
    }

    /// #958: the Machine preview pane has the box too, only while something
    /// is covered; it is the Export window's setting, and says when it
    /// leaves lines out.
    #[test]
    fn the_preview_pane_has_the_same_box_and_says_when_it_leaves_lines_out() {
        const NOTE: &str = "Covered lines are left out";
        let settings = Settings::default();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut pane = crate::views::machine_panel::MachinePanel::default();
        let mut draw = |canvas: &mut AppState, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 900.0),
                )),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                pane.ui(ui, canvas, &settings);
            })
            .cleared()
            .platform_output
            .accesskit_update
            .map_or_else(Vec::new, |u| u.nodes)
        };
        let ticked = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)]| {
            named(nodes, LEAVE_OUT).expect("the box").1.toggled()
                == Some(egui::accesskit::Toggled::True)
        };
        let noted = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)]| {
            nodes.iter().any(|(_, n)| n.value() == Some(NOTE))
        };

        // Nothing covered: no box, even with the setting on.
        let mut plain = AppState::default();
        plain.set_leave_out_covered(true);
        plain.set_machine_preview(true);
        let nodes = draw(&mut plain, Vec::new());
        assert!(named(&nodes, LEAVE_OUT).is_none() && !noted(&nodes));

        // No machine chosen.
        let mut canvas = a_line_under_a_cover();
        canvas.set_machine_preview(true);
        let shapes = canvas.view.machine.len();
        let nodes = draw(&mut canvas, Vec::new());
        assert!(!ticked(&nodes) && !noted(&nodes));
        let click = egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Click,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: named(&nodes, LEAVE_OUT).expect("the box").0,
            data: None,
        });
        draw(&mut canvas, vec![click]);
        assert!(canvas.view.leave_out_covered);
        assert!(canvas.view.machine_stale, "made again");
        canvas.refresh_machine();
        assert_eq!(canvas.view.machine.len(), shapes + 1, "cut in two");
        let nodes = draw(&mut canvas, Vec::new());
        assert!(ticked(&nodes) && noted(&nodes));

        // The Export window shows it ticked, and unticking it there unticks
        // it here.
        let mut files = FileIo::new(&ctx, None);
        files.open_export(&canvas, &settings);
        let mut window = Vec::new();
        for _ in 0..3 {
            window = export_frame(&ctx, &mut files, &mut canvas, Vec::new());
        }
        assert!(ticked(&window));
        press(&ctx, &mut files, &mut canvas, LEAVE_OUT);
        assert!(!canvas.view.leave_out_covered);
        let nodes = draw(&mut canvas, Vec::new());
        assert!(!ticked(&nodes) && !noted(&nodes));
    }

    /// #877: the note about hidden ends is for an SVG or PDF with no machine
    /// that still has some; Machine preview draws what a DXF holds.
    #[test]
    fn a_picture_says_which_hidden_ends_it_keeps() {
        use locus_export::{GradientsAs, LeaveOut, prepare_export};
        let canvas = a_line_under_a_cover();
        let doc = canvas.document();
        let note = |format: &str, profile: Option<&str>| {
            let p = profile.map(|id| locus_export::profile::find(id, &[]).unwrap());
            let rule = shown::leave_out_for(format, p.as_ref(), true);
            let made = prepare_export(doc, false, p.as_ref(), GradientsAs::Gradient, rule);
            hidden_ends_note(format, made.left_under)
        };
        for format in ["svg", "pdf"] {
            assert!(note(format, None).is_some(), "{format}");
            assert!(note(format, Some("generic-svg")).is_some(), "{format}");
        }
        assert_eq!(note("svg", Some("lightburn")), None);
        assert_eq!(note("dxf", None), None);
        assert_eq!(note("png", None), None);
        assert_eq!(hidden_ends_note("svg", 0), None);

        let mut canvas = a_line_under_a_cover();
        canvas.set_leave_out_covered(true);
        canvas.set_machine_preview(true);
        let edge = prepare_export(doc, false, None, GradientsAs::Gradient, LeaveOut::AtTheEdge);
        let dxf = locus_export::profile::find("generic-dxf", &[]).unwrap();
        let file = prepare_export(doc, false, Some(&dxf), GradientsAs::Gradient, true);
        let points = |paths: &[crate::views::canvas::MachinePath]| {
            paths.iter().map(|p| p.points.clone()).collect::<Vec<_>>()
        };
        let written = points(&crate::views::canvas::machine_paths(&file.model));
        assert_eq!(points(&canvas.view.machine), written);
        assert_eq!(
            written,
            points(&crate::views::canvas::machine_paths(&edge.model))
        );
    }

    /// #877: the preview keeps what it has while its new paths are made off
    /// the UI thread, a result the box or the drawing has left behind is
    /// thrown away, and closing the window changes neither.
    #[test]
    fn a_tick_waits_for_the_worker_and_a_late_result_is_dropped() {
        use locus_doc::{Command, Geom};
        let mut t = Threaded::new(a_line_under_a_cover());
        t.canvas.sync_machine_profile(&t.settings);
        t.canvas.set_machine_preview(true);
        t.open();
        t.finish();
        let whole = t.canvas.view.machine.len();

        // Ticked, then unticked before the answer.
        let go = Threaded::hold();
        t.canvas.set_leave_out_covered(true);
        t.frames(3);
        assert!(t.canvas.view.machine_stale);
        assert_eq!(t.canvas.view.machine.len(), whole, "the old paths");
        t.canvas.set_leave_out_covered(false);
        drop(go);
        t.finish();
        assert!(!t.canvas.view.machine_stale);
        assert_eq!(t.canvas.view.machine.len(), whole);

        // Closed before the answer: it is still waited for, not made here.
        let go = Threaded::hold();
        t.canvas.set_leave_out_covered(true);
        t.frames(3);
        t.files.close_export();
        t.frames(3);
        assert!(t.canvas.view.machine_stale);
        assert_eq!(t.canvas.view.machine.len(), whole);
        drop(go);
        t.finish();
        assert!(!t.canvas.view.machine_stale);
        assert_eq!(t.canvas.view.machine.len(), whole + 1, "cut in two");

        // The drawing changes before the answer: the preview is of the
        // drawing as it is now, and stays so.
        t.canvas.set_leave_out_covered(false);
        t.open();
        t.finish();
        let go = Threaded::hold();
        t.canvas.set_leave_out_covered(true);
        t.frames(3);
        t.canvas.apply_reporting(&point_command(500.0));
        let centre = t
            .canvas
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Point { .. }))
            .map(|(id, _)| id)
            .max()
            .expect("the point");
        t.canvas.apply_reporting(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Circle {
                center: centre,
                radius: 3.0,
            },
        });
        assert_eq!(t.canvas.view.machine.len(), whole, "not made here");
        drop(go);
        t.finish();
        t.frames(4);
        assert_eq!(
            t.canvas.view.machine.len(),
            whole + 2,
            "cut in two, and the circle"
        );
    }

    /// A circle of its own, as one more preview path.
    fn add_circle(canvas: &mut AppState, x: f64) {
        canvas.apply_reporting(&point_command(x));
        let centre = canvas
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, locus_doc::Geom::Point { .. }))
            .map(|(id, _)| id)
            .max()
            .expect("the point");
        canvas.apply_reporting(&locus_doc::Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: locus_doc::Geom::Circle {
                center: centre,
                radius: 3.0,
            },
        });
    }

    /// #932: turning Machine preview on and editing with it on prepare it on
    /// the worker. The last one stays, and says so, until the new one is
    /// there; a result the drawing has left behind is never shown.
    #[test]
    fn the_preview_is_prepared_off_the_ui_thread() {
        let mut t = Threaded::new(a_line_under_a_cover());
        t.canvas.sync_machine_profile(&t.settings);
        let go = Threaded::hold();
        t.canvas.set_machine_preview(true);
        t.frames(1);
        assert!(t.files.working(), "on the worker");
        assert!(t.canvas.view.machine.is_empty() && t.canvas.view.machine_stale);
        assert!(!t.canvas.view.machine_updating, "not for a moment");
        t.frames(4);
        assert!(t.canvas.view.machine_updating);
        drop(go);
        t.finish();
        assert!(!t.canvas.view.machine_stale && !t.canvas.view.machine_updating);
        let first = t.canvas.view.machine.len();
        assert!(first > 0);

        let go = Threaded::hold();
        add_circle(&mut t.canvas, 300.0);
        t.frames(3);
        add_circle(&mut t.canvas, 400.0);
        assert_eq!(t.canvas.view.machine.len(), first, "the old paths");
        drop(go);
        t.finish();
        assert_eq!(t.canvas.view.machine.len(), first + 2);

        // Rebuilt with the drawing unchanged, as on a selection: no work.
        t.canvas.rebuild();
        t.frames(1);
        assert!(!t.canvas.view.machine_stale && !t.files.working());

        // Nothing is prepared under a held button.
        let button = |pressed| {
            vec![egui::Event::PointerButton {
                pos: egui::pos2(880.0, 880.0),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        t.frame_with(button(true));
        add_circle(&mut t.canvas, 500.0);
        t.frames(5);
        assert!(!t.files.working() && t.canvas.view.machine_stale);
        t.frame_with(button(false));
        t.finish();
        assert_eq!(t.canvas.view.machine.len(), first + 3);

        // One that dies is said once, not tried for ever.
        work::test_hooks::DIE.set(true);
        add_circle(&mut t.canvas, 600.0);
        t.finish();
        t.frames(5);
        assert!(!t.files.working() && !t.canvas.view.machine_stale);
        assert_eq!(
            t.canvas.view.machine_notes,
            ["Could not prepare the preview."]
        );

        // Another document never shows the last one's lines.
        add_circle(&mut t.canvas, 700.0);
        t.finish();
        t.canvas.load(Document::new());
        assert!(t.canvas.view.machine.is_empty());
    }

    /// One frame of the Machine pane, the canvas and the work behind them:
    /// the "Updating Machine preview…" nodes, as (id, announced).
    fn updating(
        t: &mut Threaded,
        panel: &mut crate::views::machine_panel::MachinePanel,
        events: Vec<egui::Event>,
    ) -> Vec<(egui::accesskit::NodeId, bool)> {
        t.time += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 900.0),
            )),
            time: Some(t.time),
            events,
            ..Default::default()
        };
        let (files, canvas, settings) = (&mut t.files, &mut t.canvas, &mut t.settings);
        let out = t.ctx.run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            files.export_panel(&ctx, canvas, settings);
            ui.allocate_ui(egui::vec2(800.0, 400.0), |ui| {
                panel.ui(ui, canvas, settings);
            });
            canvas.canvas_ui(ui, settings, &mut crate::app::Status::default());
        });
        let nodes = out.cleared().platform_output.accesskit_update;
        nodes
            .map_or_else(Vec::new, |u| u.nodes)
            .into_iter()
            .filter(|(_, n)| n.value() == Some(crate::views::canvas::UPDATING))
            .filter(|(_, n)| n.role() == egui::accesskit::Role::Label)
            .map(|(id, n)| (id, n.live() == Some(egui::accesskit::Live::Polite)))
            .collect()
    }

    /// The canvas says "Updating Machine preview…" to a screen reader
    /// whatever the machine; the pane shows it only with a bed to draw; and
    /// neither under a held button while nothing is running.
    #[test]
    fn the_updating_message_follows_the_bed_and_the_drag() {
        for (profile, bed) in [
            (None, false),
            (Some("generic-svg"), false),
            (Some("lightburn"), true),
        ] {
            let mut t = Threaded::new(a_line_under_a_cover());
            let panel = &mut crate::views::machine_panel::MachinePanel::default();
            t.canvas.apply_reporting(&Command::SetProfile {
                id: profile.map(str::to_owned),
            });
            t.canvas.sync_machine_profile(&t.settings);

            let go = Threaded::hold();
            t.canvas.set_machine_preview(true);
            let mut said = Vec::new();
            for _ in 0..6 {
                let now = updating(&mut t, panel, Vec::new());
                if !now.is_empty() {
                    let live: Vec<_> = now.iter().filter(|(_, live)| *live).collect();
                    assert_eq!(live.len(), 1, "{profile:?}");
                    assert_eq!(now.len(), 1 + usize::from(bed), "{profile:?}: the pane");
                    said.push(live[0].0);
                }
            }
            assert!(said.len() > 1, "{profile:?}: said");
            said.dedup();
            assert_eq!(said.len(), 1, "one node while it lasts: said once");
            drop(go);
            t.finish();
            assert!(updating(&mut t, panel, Vec::new()).is_empty());

            let button = |pressed| {
                vec![egui::Event::PointerButton {
                    pos: egui::pos2(890.0, 890.0),
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]
            };
            updating(&mut t, panel, button(true));
            add_circle(&mut t.canvas, 300.0);
            for _ in 0..6 {
                let now = updating(&mut t, panel, Vec::new());
                assert!(now.is_empty(), "{profile:?}: nothing runs yet");
            }
            assert!(t.canvas.view.machine_stale);
            let go = Threaded::hold();
            updating(&mut t, panel, button(false));
            for _ in 0..3 {
                updating(&mut t, panel, Vec::new());
            }
            let now = updating(&mut t, panel, Vec::new());
            assert_eq!(now.len(), 1 + usize::from(bed), "{profile:?}: let go");
            drop(go);
            t.finish();
        }
    }

    /// #827: a plugin format goes through the same window and Export anyway,
    /// and what is written is the drawing as it was when Export was pressed.
    #[test]
    fn a_background_format_is_written_from_the_drawing_as_it_was_at_export() {
        let settings = Settings::default();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut canvas = open_line_on_a_cut_layer();
        let mut files = FileIo::new(&ctx, None);
        assert!(files.set_deferred_formats(vec![hpgl()]).is_empty());

        files.export_as("hpgl", &canvas, &settings);
        let mut nodes = Vec::new();
        for _ in 0..3 {
            nodes = export_frame(&ctx, &mut files, &mut canvas, Vec::new());
        }
        let export = named(&nodes, "Export…").expect("the button");
        assert!(export.1.is_disabled(), "errors block it until the tick");
        assert!(named(&nodes, "Export each layer as a separate file").is_none());
        let errors = files.shown().report.counts().errors;
        let plural = if errors == 1 { "" } else { "s" };
        press(
            &ctx,
            &mut files,
            &mut canvas,
            &format!("Export anyway ({errors} error{plural})"),
        );
        let expected = prepare_as(
            canvas.document(),
            false,
            None,
            "hpgl",
            settings.export_gradients,
        );
        press(&ctx, &mut files, &mut canvas, "Export…");
        assert!(files.export.is_some(), "the window waits");

        // Edited while the plugin works: the job keeps what was agreed to.
        canvas.apply_reporting(&locus_doc::Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: locus_doc::Geom::Point {
                pos: locus_geom::Vec2::new(900.0, 900.0),
            },
        });
        // Asked again while it works: nothing new starts.
        files.start_job("hpgl", &Default::default());
        assert!(files.deferred.blocks("hpgl"));
        let (format, model) = files.take_job().expect("a job");
        assert_eq!(format, "hpgl");
        assert_eq!(model, expected.model);
        assert!(files.take_job().is_none(), "handed over once");

        let (name, bytes, mime) = files.finish_job(Ok(vec![1, 2])).expect("a file");
        assert_eq!(
            (name.as_str(), bytes, mime.as_str()),
            ("untitled.plt", vec![1, 2], "application/vnd.hp-hpgl")
        );
        assert!(files.take_done().is_some());
        assert!(!files.deferred.blocks("hpgl"));

        files.start_job("hpgl", &expected.model);
        assert!(files.finish_job(Err("it hung".to_owned())).is_none());
        assert_eq!(files.error.as_deref(), Some("Export failed: it hung."));
    }

    /// #854: the window stays, and says it is working, until the plugin
    /// answers or fails, as it does while the desktop writes. Cancel drops
    /// the file.
    #[test]
    #[allow(clippy::expect_used)]
    fn the_window_waits_for_a_background_format() {
        let settings = Settings::default();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut canvas = open_line_on_a_cut_layer();
        let mut files = FileIo::new(&ctx, None);
        files.set_deferred_formats(vec![hpgl()]);
        let asked = |files: &mut FileIo, canvas: &mut AppState| {
            files.export_as("hpgl", canvas, &settings);
            let mut nodes = Vec::new();
            for _ in 0..3 {
                nodes = export_frame(&ctx, files, canvas, Vec::new());
            }
            let anyway = nodes
                .iter()
                .filter_map(|(_, n)| n.label())
                .find(|l| l.starts_with("Export anyway"))
                .expect("Export anyway")
                .to_owned();
            press(&ctx, files, canvas, &anyway);
            let nodes = press(&ctx, files, canvas, "Export…");
            files.take_job().expect("a job");
            nodes
        };

        let nodes = asked(&mut files, &mut canvas);
        assert!(files.export.is_some(), "open while the plugin works");
        let export = named(&nodes, "Export…").expect("Export");
        assert!(export.1.is_disabled());
        assert!(files.finish_job(Err("it hung".to_owned())).is_none());
        assert!(files.export.is_some(), "stays after a failure");
        files.error = None;

        press(&ctx, &mut files, &mut canvas, "Export…");
        files.take_job().expect("asked again");
        assert!(files.finish_job(Ok(vec![1])).is_some());
        assert!(files.export.is_none(), "closes with the file");

        asked(&mut files, &mut canvas);
        press(&ctx, &mut files, &mut canvas, "Cancel");
        assert!(files.export.is_none());
        assert!(files.finish_job(Ok(vec![1])).is_none(), "no file");
        assert_eq!(files.error, None);
    }

    /// #827: a removed plugin's format goes, also from a window open on it,
    /// and a plugin can't take a built-in format's id.
    #[test]
    fn a_background_format_can_go_away() {
        let settings = Settings::default();
        let ctx = egui::Context::default();
        let canvas = open_line_on_a_cut_layer();
        let mut files = FileIo::new(&ctx, None);
        let taken = DeferredFormat {
            id: "svg".to_owned(),
            ..hpgl()
        };
        assert_eq!(files.set_deferred_formats(vec![taken]), ["svg"]);
        assert!(!files.deferred.is("svg"));

        files.set_deferred_formats(vec![hpgl()]);
        files.export_as("hpgl", &canvas, &settings);
        assert!(files.export.is_some());
        files.set_deferred_formats(Vec::new());
        assert!(files.export.is_none(), "the window closes");
        assert!(files.error.is_some(), "and says why");
        assert!(files.take_job().is_none());
    }

    /// #809: what the tickbox warns about.
    #[test]
    fn override_warnings_name_only_what_can_go_wrong() {
        let settings = Settings::default();
        let canvas = open_line_on_a_cut_layer();
        let prepared = prepare_as(
            canvas.document(),
            false,
            None,
            "svg",
            settings.export_gradients,
        );
        assert_eq!(
            override_warnings("svg", &prepared),
            ["Open paths won't cut a piece free."]
        );
        // No Cut layer: nothing for SVG, "check it" for a cutter's file.
        let plain = prepare_as(
            &Document::new(),
            false,
            None,
            "dxf",
            settings.export_gradients,
        );
        assert!(override_warnings("svg", &plain).is_empty());
        for f in ["dxf", "hpgl"] {
            assert_eq!(
                override_warnings(f, &plain),
                ["Check the result before you cut it."]
            );
        }
    }

    /// #559: in the export window the bed preview grows with the window,
    /// comes below the buttons, and the buttons stay in sight at the
    /// smallest size too. In real egui frames.
    #[test]
    fn the_export_preview_grows_with_the_window() {
        use egui::accesskit::Role;
        let mut settings = Settings::default();
        let mut canvas = AppState::default(); // the demo sketch
        assert!(canvas.choose_profile(Some("lightburn".into()), &settings));
        canvas.view.profile_offer = None;
        let mut sizes = Vec::new();
        for (w, h) in [(400.0, 320.0), (560.0, 680.0), (1100.0, 950.0)] {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut files = FileIo::new(&ctx, None);
            files.open_export(&canvas, &settings);
            assert!(files.export.is_some());
            let title = "Export SVG";
            let mut out = None;
            for _ in 0..6 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(w + 40.0, h + 80.0),
                    )),
                    ..Default::default()
                };
                out = Some(
                    ctx.run_ui(input, |ui| {
                        // The window at the size the user left it.
                        let ctx = ui.ctx().clone();
                        files.export_panel_sized(&ctx, &mut canvas, &mut settings, [w, h]);
                    })
                    .cleared(),
                );
            }
            let id = egui::Id::unique(("locus-dialog", title));
            let window = ctx.memory(|m| m.area_rect(id)).expect("the window");
            let bed = files.bed_view.drawn().expect("the bed");
            let tree = out
                .and_then(|o| o.platform_output.accesskit_update)
                .expect("accesskit");
            for label in ["Apply auto-fixes", "Export…", "Cancel"] {
                let b = tree
                    .nodes
                    .iter()
                    .find(|(_, n)| {
                        n.role() == Role::Button && n.label().is_some_and(|l| l == label)
                    })
                    .and_then(|(_, n)| n.bounds())
                    .unwrap_or_else(|| panic!("{label} in {w} × {h}"));
                assert!(
                    b.y1 as f32 <= window.bottom() && b.x1 as f32 <= window.right(),
                    "{label} in sight at {w} × {h}: {b:?} {window:?}"
                );
                assert!(b.y1 as f32 <= bed.top(), "the bed is below {label}");
            }
            sizes.push(bed.size());
        }
        assert!(sizes[0].y >= 139.0, "a sensible least size: {sizes:?}");
        assert!(
            sizes[2].x > sizes[1].x + 300.0 && sizes[2].y > sizes[1].y + 150.0,
            "{sizes:?}"
        );
    }

    // ── #837: prepared and written on a thread ───────────────────────────

    /// A window and canvas whose export work runs on a real thread.
    struct Threaded {
        ctx: egui::Context,
        files: FileIo,
        canvas: AppState,
        settings: Settings,
        time: f64,
        nodes: Vec<(egui::accesskit::NodeId, egui::accesskit::Node)>,
    }

    impl Threaded {
        fn new(mut canvas: AppState) -> Self {
            work::test_hooks::THREADED.set(true);
            // As the app has it (#932).
            canvas.view.preview_on_worker = true;
            background::SAVED.take();
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let files = FileIo::new(&ctx, None);
            Self {
                ctx,
                files,
                canvas,
                settings: Settings::default(),
                time: 0.0,
                nodes: Vec::new(),
            }
        }

        fn rectangle() -> Self {
            Self::new(AppState::default())
        }

        /// Hold the next piece of work until the sender is used or dropped.
        fn hold() -> std::sync::mpsc::Sender<()> {
            let (go, wait) = std::sync::mpsc::channel();
            work::test_hooks::HOLD.set(Some(wait));
            go
        }

        fn frame_with(&mut self, events: Vec<egui::Event>) {
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (files, canvas, settings) = (&mut self.files, &mut self.canvas, &mut self.settings);
            self.nodes = self
                .ctx
                .run_ui(input, |ui| {
                    let ctx = ui.ctx().clone();
                    files.export_panel(&ctx, canvas, settings);
                })
                .cleared()
                .platform_output
                .accesskit_update
                .map_or_else(Vec::new, |u| u.nodes);
        }

        fn frames(&mut self, n: usize) {
            for _ in 0..n {
                self.frame_with(Vec::new());
            }
        }

        /// Frames until no work is left.
        #[track_caller]
        fn finish(&mut self) {
            for _ in 0..1000 {
                self.frames(1);
                if !self.files.busy() {
                    self.frames(1);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the work never ended");
        }

        fn says(&self, text: &str) -> bool {
            self.nodes.iter().any(|(_, n)| {
                n.value() == Some(text) && n.live() == Some(egui::accesskit::Live::Polite)
            })
        }

        #[track_caller]
        fn press(&mut self, label: &str) {
            let id = named(&self.nodes, label).expect(label).0;
            self.frame_with(vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: id,
                    data: None,
                },
            )]);
        }

        fn escape(&mut self) {
            self.frame_with(vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        }

        fn export(&mut self, format: &str) {
            let (canvas, settings) = (&self.canvas, &self.settings);
            self.files.begin_export(format, canvas, settings);
        }

        fn open(&mut self) {
            let (canvas, settings) = (&self.canvas, &self.settings);
            self.files.open_export(canvas, settings);
        }

        /// What `format` writes when everything is done directly.
        fn direct(&self, format: &str) -> Vec<u8> {
            let profile =
                crate::views::machine_profile::current(self.canvas.document(), &self.settings);
            let prepared = prepare_as(
                self.canvas.document(),
                false,
                profile.as_ref(),
                format,
                self.settings.export_gradients,
            );
            let mut registry = locus_export::Registry::builtin();
            // As the Export window's box has it (#1045).
            let compress = self.settings.export_pdf_compress;
            registry.register(Box::new(locus_export::PdfExporter { compress }));
            let exporter = registry.get(format).expect("built in");
            exporter.export(&prepared.model).expect("written").bytes
        }

        fn add_point(&mut self) {
            self.canvas.apply_reporting(&point_command(300.0));
        }
    }

    fn point_command(x: f64) -> locus_doc::Command {
        locus_doc::Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: locus_doc::Geom::Point {
                pos: locus_geom::Vec2::new(x, x),
            },
        }
    }

    fn saved() -> Vec<(String, Vec<u8>)> {
        background::SAVED.take()
    }

    #[test]
    fn a_thread_writes_the_same_bytes_as_a_direct_call() {
        for format in ["svg", "pdf", "dxf"] {
            let mut t = Threaded::rectangle();
            t.export(format);
            t.finish();
            // A PDF asks first (#1045).
            if format == "pdf" {
                t.press("Export…");
                t.finish();
            }
            assert!(t.files.export.is_none(), "{format}: nothing to ask");
            assert_eq!(saved(), [(format.to_owned(), t.direct(format))], "{format}");
        }
    }

    /// #1045: File ▸ Export ▸ PDF… opens the Export window with the box, and
    /// writes nothing until Export is pressed; SVG and DXF have nothing to ask.
    #[test]
    fn a_pdf_asks_before_it_is_written_and_svg_and_dxf_do_not() {
        for format in ["svg", "dxf"] {
            let mut t = Threaded::rectangle();
            t.export(format);
            t.finish();
            assert!(t.files.export.is_none(), "{format}");
            assert_eq!(saved().len(), 1, "{format}");
        }
        let mut t = Threaded::rectangle();
        t.export("pdf");
        t.finish();
        assert!(t.files.export.is_some(), "the window");
        assert!(named(&t.nodes, "Compress the file (smaller)").is_some());
        assert_eq!(saved(), [], "nothing before Export");
        t.press("Compress the file (smaller)");
        assert!(!t.settings.export_pdf_compress);
        t.press("Export…");
        t.finish();
        assert_eq!(saved(), [("pdf".to_owned(), t.direct("pdf"))]);
    }

    /// #1043, #1045: a halftone on a layer that isn't Draw: File ▸ Export ▸
    /// PDF… opens the window, which says before writing that it is left out.
    #[test]
    fn a_pdf_of_a_halftone_on_a_cut_layer_says_it_is_left_out() {
        use locus_doc::region_fill::RegionFill;
        use locus_doc::{LayerProps, OperationKind};
        let mut canvas = AppState::untitled();
        let layer = Document::default_layer();
        coloured_circle(&mut canvas, layer, 10.0);
        let regions = canvas.regions().iter().map(|r| r.key.clone()).collect();
        canvas.apply_reporting(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill {
                halftone: Some(Box::default()),
                ..RegionFill::colour([200, 0, 0])
            }),
        });
        let props = LayerProps {
            operation: Some(OperationKind::Cut.default_operation()),
            ..Default::default()
        };
        canvas.apply_reporting(&Command::SetLayerProps { id: layer, props });
        let mut t = Threaded::new(canvas);
        t.export("pdf");
        t.finish();
        assert!(t.files.export.is_some(), "the window");
        let note = "Note: 1 coloured area on Layer 1 won't have its colour in the file, \
                    because the layer is Cut. To export a colour, change the layer to Draw.";
        assert!(
            t.nodes
                .iter()
                .any(|(_, n)| n.value() == Some(note) || n.label() == Some(note)),
            "{:?}",
            t.nodes
                .iter()
                .filter_map(|(_, n)| n.value().or(n.label()))
                .collect::<Vec<_>>()
        );
        assert_eq!(saved(), [], "nothing before Export");
    }

    #[test]
    fn png_and_per_layer_files_are_the_same_bytes_too() {
        let mut t = Threaded::rectangle();
        t.export("png");
        t.finish();
        t.press("Export…");
        t.finish();
        assert_eq!(saved(), [("png".to_owned(), t.direct("png"))]);

        t.files.export_each_layer = true;
        t.export("svg");
        t.finish();
        let profile = crate::views::machine_profile::current(t.canvas.document(), &t.settings);
        let prepared = prepare_as(
            t.canvas.document(),
            false,
            profile.as_ref(),
            "svg",
            t.settings.export_gradients,
        );
        let layers = locus_export::split_layers(&prepared.model);
        let registry = locus_export::Registry::builtin();
        let svg = registry.get("svg").expect("built in");
        let direct: Vec<(String, Vec<u8>)> = locus_export::file_names("untitled", &layers, "svg")
            .into_iter()
            .zip(&layers)
            .map(|(name, l)| (name, svg.export(&l.model).expect("written").bytes))
            .collect();
        assert!(!direct.is_empty());
        assert_eq!(saved(), direct);
    }

    #[test]
    fn a_wait_is_said_only_once_it_is_long() {
        let mut t = Threaded::rectangle();
        let go = Threaded::hold();
        t.export("svg");
        t.frames(1);
        assert!(!t.says(background::PREPARING), "not at once");
        t.frames(4);
        assert!(t.says(background::PREPARING), "after a while, out loud");
        assert!(named(&t.nodes, "Cancel").is_some());
        drop(go);
        t.finish();
        assert!(!t.says(background::PREPARING));
        assert_eq!(saved().len(), 1);
    }

    // ── #844: where the keyboard is while an export is prepared ────────────

    /// The Export window in a window of its own, as on desktop.
    #[derive(Default)]
    struct OwnWindow {
        /// The focused control's name.
        focus: String,
        /// What it has said politely, one entry a change.
        said: Vec<String>,
        /// Keys for its next frame.
        keys: Vec<egui::Event>,
        /// Drop the keyboard focus on its next frame.
        blur: bool,
        /// Its clock: what is said waits on it.
        time: f64,
        /// A list, menu or colour pop-up is open in it.
        popup: bool,
        /// The web page's copy of it.
        mirror: locus_web_a11y::mirror::Mirror,
        /// Its tree's words, and whose they are.
        words: Vec<(String, egui::accesskit::NodeId)>,
    }

    type Own = std::rc::Rc<std::cell::RefCell<OwnWindow>>;

    fn own_window(t: &Threaded) -> Own {
        t.ctx.set_embed_viewports(false);
        let own = Own::default();
        let shared = own.clone();
        egui::Context::set_immediate_viewport_renderer(move |ctx, child| {
            let id = child.ids.this;
            let mut show = child.viewport_ui_cb;
            let (time, events) = {
                let mut own = shared.borrow_mut();
                own.time += 0.1;
                (own.time, std::mem::take(&mut own.keys))
            };
            let input = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 700.0),
                )),
                time: Some(time),
                focused: true,
                events,
                ..Default::default()
            };
            let blur = std::mem::take(&mut shared.borrow_mut().blur);
            let out = ctx
                .run_ui(input, |ui| {
                    if blur && let Some(id) = ui.memory(|m| m.focused()) {
                        ui.memory_mut(|m| m.surrender_focus(id));
                    }
                    show(ui);
                    shared.borrow_mut().popup = egui::Popup::is_any_open(ui.ctx());
                })
                .cleared();
            let Some(u) = &out.platform_output.accesskit_update else {
                return;
            };
            let mut own = shared.borrow_mut();
            own.mirror.update(u);
            own.words = u
                .nodes
                .iter()
                .filter_map(|(i, n)| Some((n.label().or(n.value())?.to_owned(), *i)))
                .collect();
            let focused = u.nodes.iter().find(|(i, _)| *i == u.focus);
            let name = focused.and_then(|(_, n)| n.label().or(n.value()));
            name.unwrap_or_default().clone_into(&mut own.focus);
            let polite = u
                .nodes
                .iter()
                .filter(|(_, n)| n.live() == Some(egui::accesskit::Live::Polite));
            for text in polite.filter_map(|(_, n)| n.value()) {
                if own.said.last().is_none_or(|l| l != text) {
                    own.said.push(text.to_owned());
                }
            }
        });
        own
    }

    fn key_event(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn press_in(t: &mut Threaded, own: &Own, key: egui::Key) {
        own.borrow_mut()
            .keys
            .extend([true, false].map(|p| key_event(key, p)));
        t.frames(3);
    }

    #[track_caller]
    fn tab_to(t: &mut Threaded, own: &Own, name: &str) {
        for _ in 0..12 {
            if own.borrow().focus == name {
                return;
            }
            press_in(t, own, egui::Key::Tab);
        }
        panic!("Tab never reaches {name}");
    }

    /// A screen reader's focus on what says `name`, passed on or not as the
    /// web page decides.
    #[track_caller]
    fn reader_focuses(t: &mut Threaded, own: &Own, name: &str) {
        let action = egui::accesskit::Action::Focus;
        let found = own.borrow().words.iter().find(|(w, _)| w == name).cloned();
        let id = found.expect(name).1;
        if own.borrow().mirror.asks(id.0, action) {
            own.borrow_mut()
                .keys
                .push(egui::Event::AccessKitActionRequest(
                    egui::accesskit::ActionRequest {
                        action,
                        target_tree: egui::accesskit::TreeId::ROOT,
                        target_node: id,
                        data: None,
                    },
                ));
        }
        t.frames(1);
    }

    /// An open Export window still preparing, and what lets it finish.
    fn preparing() -> (Threaded, Own, std::sync::mpsc::Sender<()>) {
        let mut t = Threaded::rectangle();
        t.canvas.apply_reporting(&point_command(200.0));
        let own = own_window(&t);
        let go = Threaded::hold();
        t.open();
        t.frames(8);
        (t, own, go)
    }

    fn ready(t: &mut Threaded, go: std::sync::mpsc::Sender<()>) {
        drop(go);
        t.finish();
        t.frames(4);
    }

    /// The Export window ready, its Machine list open and the keyboard on
    /// the list's first other row. Returns what the list's button reads.
    fn machine_list_open() -> (Threaded, Own, String) {
        let (mut t, own, go) = preparing();
        ready(&mut t, go);
        let current = t.files.export.as_ref().unwrap().profile.as_ref();
        let current = current.map_or("None", |p| p.name.as_str()).to_owned();
        tab_to(&mut t, &own, &current);
        press_in(&mut t, &own, egui::Key::Enter);
        assert!(own.borrow().popup, "Enter opens the list");
        press_in(&mut t, &own, egui::Key::Tab);
        assert_ne!(own.borrow().focus, current, "a row has the keyboard");
        (t, own, current)
    }

    /// #642: the arrow that folds the placement has a name.
    #[test]
    fn the_placement_arrow_has_a_name() {
        let (mut t, own, _) = machine_list_open();
        press_in(&mut t, &own, egui::Key::Enter);
        t.frames(8);
        t.canvas.view.profile_offer = None;
        t.frames(8);
        tab_to(&mut t, &own, "Placement on the bed");
    }

    /// #854: a row picked with the keyboard shuts the list, as a click does,
    /// and the keyboard is back on the list's button.
    #[test]
    fn a_machine_picked_with_the_keyboard_shuts_the_list() {
        for key in [egui::Key::Enter, egui::Key::Space] {
            let (mut t, own, _) = machine_list_open();
            let picked = own.borrow().focus.clone();
            press_in(&mut t, &own, key);
            t.frames(4);
            assert!(!own.borrow().popup, "{key:?}: the list is shut");
            assert_eq!(own.borrow().focus, picked, "{key:?}: on the button");
        }
    }

    /// #854: one Esc does one thing: the open list first, then the window.
    #[test]
    fn esc_shuts_the_machine_list_before_the_window() {
        let (mut t, own, current) = machine_list_open();
        press_in(&mut t, &own, egui::Key::Escape);
        assert!(!own.borrow().popup, "the list is shut");
        assert!(t.files.export.is_some(), "the window is still open");
        assert_eq!(own.borrow().focus, current, "on the list's button");
        press_in(&mut t, &own, egui::Key::Escape);
        assert!(t.files.export.is_none(), "the next Esc closes the window");
    }

    /// #854: cancelling the save window goes back to Export, its settings
    /// kept and the keyboard on Export…; saving then closes it.
    #[test]
    fn a_cancelled_save_goes_back_to_export() {
        for per_layer in [false, true] {
            let (mut t, own, go) = preparing();
            ready(&mut t, go);
            t.files.export.as_mut().unwrap().per_layer = per_layer;
            tab_to(&mut t, &own, "Export…");
            background::CANCEL.set(true);
            press_in(&mut t, &own, egui::Key::Enter);
            t.finish();
            t.frames(4);
            assert!(!background::CANCEL.get(), "the save window was asked for");
            assert!(background::SAVED.take().is_empty());
            let panel = t.files.export.as_ref().expect("still open");
            assert_eq!(panel.per_layer, per_layer);
            assert_eq!(own.borrow().focus, "Export…");
            press_in(&mut t, &own, egui::Key::Enter);
            t.finish();
            assert!(!background::SAVED.take().is_empty(), "saved this time");
            assert!(t.files.export.is_none(), "and closed");
        }
    }

    /// #854: No to "Replace existing files?" leaves the files as they are
    /// and goes back to Export, the keyboard on Export….
    #[test]
    fn answering_no_to_replacing_files_goes_back_to_export() {
        let dir = std::env::temp_dir().join(format!("locus-app-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files = || -> Vec<(std::path::PathBuf, Vec<u8>)> {
            let entries = std::fs::read_dir(&dir).unwrap();
            entries
                .map(|e| e.unwrap().path())
                .map(|p| (p.clone(), std::fs::read(p).unwrap()))
                .collect()
        };
        let (mut t, own, go) = preparing();
        ready(&mut t, go);
        let export = |t: &mut Threaded, own: &Own, replace: bool| {
            t.files.export.as_mut().unwrap().per_layer = true;
            tab_to(t, own, "Export…");
            background::FOLDER.set(Some((dir.clone(), replace)));
            press_in(t, own, egui::Key::Enter);
            t.finish();
            t.frames(4);
            background::FOLDER.take();
        };
        // Into an empty folder, to have files that are there already.
        export(&mut t, &own, false);
        assert!(!files().is_empty(), "written");
        for (path, _) in files() {
            std::fs::write(path, b"old").unwrap();
        }
        t.open();
        t.frames(8);
        t.finish();
        t.frames(4);
        export(&mut t, &own, false);
        assert!(files().iter().all(|(_, b)| b == b"old"), "nothing replaced");
        assert!(t.files.export.is_some(), "still open");
        assert_eq!(own.borrow().focus, "Export…");
        export(&mut t, &own, true);
        assert!(files().iter().all(|(_, b)| b != b"old"), "replaced on Yes");
        assert!(t.files.export.is_none(), "and closed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #847: a window closed and opened again is opening again, whether the
    /// export is ready at once or waited for.
    #[test]
    fn a_reopened_window_takes_the_keyboard_again() {
        for slow in [false, true] {
            let mut t = Threaded::rectangle();
            let own = own_window(&t);
            for round in 0..3 {
                // Slow: a change each round, so that it is prepared again.
                // Quick: none, so what was prepared is shown at once.
                if slow {
                    t.canvas
                        .apply_reporting(&point_command(200.0 + f64::from(round)));
                }
                let go = slow.then(Threaded::hold);
                t.open();
                t.frames(8);
                if let Some(go) = go {
                    ready(&mut t, go);
                } else {
                    t.finish();
                    t.frames(4);
                }
                assert_eq!(
                    own.borrow().focus,
                    "Export…",
                    "slow {slow}, opening {round}"
                );
                press_in(&mut t, &own, egui::Key::Escape);
                t.frames(8);
                assert!(t.files.export.is_none(), "slow {slow}, opening {round}");
                own.borrow_mut().focus.clear();
            }
        }
    }

    /// #847, the owner's fault: the Export window was still open (behind the
    /// main window) when a PNG was asked for again and had to be made afresh.
    /// The window is reused, so nothing about it is "opening": Export… lost
    /// the keyboard as it was disabled, and nothing took it.
    #[test]
    fn a_fresh_png_in_a_window_already_open_gets_the_keyboard() {
        let mut bad = Vec::new();
        for release in [None, Some(0), Some(1), Some(2), Some(6), Some(30)] {
            let mut t = Threaded::rectangle();
            t.canvas.apply_reporting(&point_command(222.0));
            t.canvas.apply_reporting(&locus_doc::Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom: locus_doc::Geom::Circle {
                    center: locus_doc::EntityId::new(2),
                    radius: 222.0,
                },
            });
            let own = own_window(&t);
            t.open();
            t.finish();
            t.frames(8);
            // SVG to PNG, then PNG afresh, then PNG reused.
            for (round, change) in [(0, false), (1, true), (2, true), (3, false)] {
                if change {
                    t.canvas
                        .apply_reporting(&point_command(300.0 + f64::from(round)));
                }
                t.frames(12);
                work::test_hooks::QUICK_DONE.set(release.is_none());
                let go = release.map(|_| Threaded::hold());
                t.files.open_export_png(&t.canvas, &t.settings);
                if let (Some(go), Some(n)) = (go, release) {
                    t.frames(n);
                    drop(go);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                work::test_hooks::QUICK_DONE.set(false);
                t.frames(2);
                t.finish();
                t.frames(20);
                if own.borrow().focus != "Export…" {
                    bad.push(format!(
                        "release {release:?} round {round}: {:?}",
                        own.borrow().focus
                    ));
                }
                // A held gate nothing took must not hold the next round.
                work::test_hooks::HOLD.take();
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// #847: Export… taken away from under the keyboard, after the person
    /// had Tabbed to it, by a change to the drawing: the keyboard goes to the
    /// line and back to Export….
    #[test]
    fn export_disabled_with_the_keyboard_on_it_does_not_drop_it() {
        let mut t = Threaded::rectangle();
        let own = own_window(&t);
        t.open();
        t.finish();
        t.frames(8);
        press_in(&mut t, &own, egui::Key::Tab);
        tab_to(&mut t, &own, "Export…");
        let go = Threaded::hold();
        t.add_point();
        t.frames(12);
        assert!(!own.borrow().focus.is_empty(), "while preparing");
        ready(&mut t, go);
        assert_eq!(own.borrow().focus, "Export…");
    }

    /// #843: the line the keyboard waits on has a role, so that a screen
    /// reader has something to read where the focus is. Not a button's.
    #[test]
    fn the_waiting_line_has_a_role() {
        let mut t = Threaded::rectangle();
        let go = Threaded::hold();
        t.open();
        t.frames(8);
        let line = egui::Id::unique("locus.export.wait").accesskit_id();
        let found = t.nodes.iter().find(|(id, _)| *id == line);
        assert_eq!(
            found.map(|(_, n)| (n.role(), n.label())),
            Some((egui::accesskit::Role::Note, Some("Preparing…")))
        );
        drop(go);
        t.finish();
    }

    /// #847: however the keyboard got lost, while the person has done
    /// nothing it comes back: on the line while preparing, then on Export….
    #[test]
    fn a_keyboard_lost_by_itself_comes_back() {
        let mut t = Threaded::rectangle();
        let own = own_window(&t);
        let go = Threaded::hold();
        t.open();
        t.frames(8);
        own.borrow_mut().blur = true;
        t.frames(3);
        assert!(!own.borrow().focus.is_empty(), "while preparing");
        ready(&mut t, go);
        assert_eq!(own.borrow().focus, "Export…");
        for _ in 0..3 {
            own.borrow_mut().blur = true;
            t.frames(3);
            assert_eq!(own.borrow().focus, "Export…", "once ready");
        }
        // A press of the person's own that leaves nothing is left alone.
        press_in(&mut t, &own, egui::Key::Tab);
        own.borrow_mut().blur = true;
        own.borrow_mut().focus.clear();
        t.frames(3);
        assert_eq!(own.borrow().focus, "", "after the person moved");
    }

    /// #847: closed with Cancel, the window opens on Export… again, not on
    /// the Cancel it was closed from, ready or still preparing.
    #[test]
    fn a_window_closed_with_cancel_opens_on_export_again() {
        let mut t = Threaded::rectangle();
        let own = own_window(&t);
        t.open();
        t.finish();
        t.frames(8);
        for change in [false, true] {
            press_in(&mut t, &own, egui::Key::Tab);
            tab_to(&mut t, &own, "Cancel");
            press_in(&mut t, &own, egui::Key::Enter);
            t.frames(8);
            assert!(t.files.export.is_none());
            own.borrow_mut().focus.clear();
            if change {
                t.add_point();
                t.frames(12);
            }
            t.open();
            t.finish();
            t.frames(8);
            assert_eq!(own.borrow().focus, "Export…", "changed {change}");
        }
    }

    /// What Enter does while nothing in Export has the keyboard.
    #[test]
    fn enter_with_nothing_focused_exports() {
        let mut t = Threaded::rectangle();
        let own = own_window(&t);
        t.open();
        t.frames(8);
        t.finish();
        t.frames(4);
        // A first Esc would close: take the focus away as a click on the
        // window's background does.
        own.borrow_mut().blur = true;
        t.frames(3);
        assert!(saved().is_empty());
        press_in(&mut t, &own, egui::Key::Enter);
        t.finish();
        assert_eq!(saved().len(), 1);
    }

    #[test]
    fn a_slow_prepare_waits_on_its_line_then_hands_over_to_export() {
        let (mut t, own, go) = preparing();
        assert_eq!(own.borrow().focus, background::PREPARING);
        press_in(&mut t, &own, egui::Key::Enter);
        assert!(t.files.export.is_some(), "Enter closes nothing");
        ready(&mut t, go);
        assert_eq!(own.borrow().focus, "Export…");
        assert!(saved().is_empty(), "the early Enter does not count");
        assert_eq!(
            own.borrow().said,
            [background::PREPARING, "Ready to export"]
        );
    }

    #[test]
    fn an_enter_still_down_when_ready_does_not_export() {
        let (mut t, own, go) = preparing();
        own.borrow_mut()
            .keys
            .push(key_event(egui::Key::Enter, true));
        t.frames(1);
        ready(&mut t, go);
        assert_eq!(own.borrow().focus, "Ready to export");
        own.borrow_mut()
            .keys
            .push(key_event(egui::Key::Enter, false));
        t.frames(4);
        assert_eq!(own.borrow().focus, "Export…");
        assert!(saved().is_empty());
    }

    #[test]
    fn moving_before_it_is_ready_keeps_the_keyboard_where_it_is() {
        let (mut t, own, go) = preparing();
        tab_to(&mut t, &own, "Manage…");
        ready(&mut t, go);
        assert_eq!(own.borrow().focus, "Manage…");

        let (mut t, own, go) = preparing();
        own.borrow_mut().keys.push(egui::Event::PointerButton {
            pos: egui::pos2(1.0, 1.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        t.frames(1);
        ready(&mut t, go);
        assert_ne!(own.borrow().focus, "Export…", "a click stops the hand-over");
    }

    /// #843: a reader on plain words, or on a button not yet enabled, has
    /// moved nothing. On a control that takes the keyboard it has.
    #[test]
    fn only_a_readers_focus_on_a_control_stops_the_hand_over() {
        for name in ["Machine", "Export…"] {
            let (mut t, own, go) = preparing();
            reader_focuses(&mut t, &own, name);
            ready(&mut t, go);
            assert_eq!(own.borrow().focus, "Export…", "after {name}");
        }
        for name in ["Cancel", "Export each layer as a separate file"] {
            let (mut t, own, go) = preparing();
            reader_focuses(&mut t, &own, name);
            assert_eq!(own.borrow().focus, name);
            ready(&mut t, go);
            // The findings appear above it; it stays where it is.
            assert_eq!(own.borrow().focus, name);
        }
    }

    /// #854: lines appearing above a control, or going again, do not take
    /// the keyboard off it.
    #[test]
    fn the_keyboard_stays_put_when_the_findings_change() {
        let mut t = Threaded::rectangle();
        t.canvas.apply_reporting(&point_command(10.0));
        t.canvas.apply_reporting(&point_command(30.0));
        let points: Vec<_> = t
            .canvas
            .document()
            .entities()
            .iter()
            .map(|(id, _)| id)
            .collect();
        let line = locus_doc::Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: locus_doc::Geom::Line {
                start: points[0],
                end: points[1],
            },
        };
        assert!(t.canvas.apply_reporting(&line));
        let own = own_window(&t);
        t.open();
        t.finish();
        t.frames(8);
        let counted = |own: &Own| {
            let own = own.borrow();
            let found = own.words.iter().find(|w| w.0.ends_with("warning(s)"));
            found.expect("the count").0.clone()
        };
        let before = counted(&own);
        let mut bad = Vec::new();
        for name in ["Export each layer as a separate file", "Cancel"] {
            tab_to(&mut t, &own, name);
            t.canvas.apply_reporting(&line);
            t.frames(12);
            t.finish();
            t.frames(8);
            assert_ne!(counted(&own), before, "a finding appeared");
            if own.borrow().focus != name {
                bad.push(format!("{name}, appearing: {:?}", own.borrow().focus));
            }
            tab_to(&mut t, &own, name);
            t.canvas.undo();
            t.frames(12);
            t.finish();
            t.frames(8);
            assert_eq!(counted(&own), before, "and went");
            if own.borrow().focus != name {
                bad.push(format!("{name}, going: {:?}", own.borrow().focus));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn a_later_prepare_does_not_move_the_keyboard_again() {
        let (mut t, own, go) = preparing();
        ready(&mut t, go);
        tab_to(&mut t, &own, "Manage…");
        let go = Threaded::hold();
        t.files.export.as_mut().expect("open").fixed = true;
        t.frames(8);
        ready(&mut t, go);
        assert_eq!(own.borrow().focus, "Manage…");
    }

    #[test]
    fn a_quick_prepare_opens_on_export_and_says_nothing() {
        let mut t = Threaded::rectangle();
        work::test_hooks::THREADED.set(false);
        t.canvas.apply_reporting(&point_command(200.0));
        let own = own_window(&t);
        t.open();
        t.frames(8);
        assert_eq!(own.borrow().focus, "Export…");
        assert!(own.borrow().said.is_empty(), "{:?}", own.borrow().said);
    }

    #[test]
    fn esc_still_closes_while_preparing() {
        let (mut t, own, _go) = preparing();
        press_in(&mut t, &own, egui::Key::Escape);
        assert!(t.files.export.is_none());
    }

    #[test]
    fn the_keyboard_is_not_lost_while_an_export_is_written() {
        let (mut t, own, go) = preparing();
        ready(&mut t, go);
        let go = Threaded::hold();
        press_in(&mut t, &own, egui::Key::Enter);
        t.frames(8);
        press_in(&mut t, &own, egui::Key::Enter);
        assert!(t.files.export.is_some(), "a second Enter cancels nothing");
        tab_to(&mut t, &own, "Cancel");
        ready(&mut t, go);
        assert!(t.files.export.is_none(), "written, so the window closes");
    }

    #[test]
    fn enter_does_not_cancel_an_export_that_has_no_window() {
        let mut t = Threaded::rectangle();
        t.canvas.apply_reporting(&point_command(200.0));
        let go = Threaded::hold();
        t.export("svg");
        t.frames(8);
        let focused = |t: &Threaded| {
            let id = t.ctx.memory(|m| m.focused())?.accesskit_id();
            let (_, n) = t.nodes.iter().find(|(i, _)| *i == id)?;
            n.label().or(n.value()).map(str::to_owned)
        };
        assert_eq!(focused(&t).as_deref(), Some(background::PREPARING));
        t.frame_with(vec![key_event(egui::Key::Enter, true)]);
        t.frames(2);
        assert!(t.files.background.order().is_some(), "still wanted");
        drop(go);
        t.finish();
        assert_eq!(saved().len(), 1);
    }

    #[test]
    fn a_change_while_preparing_is_never_written_or_shown() {
        type Change = fn(&mut Threaded);
        let changes: [(&str, Change); 7] = [
            ("edit", |t| t.add_point()),
            ("undo", |t| {
                t.canvas.undo();
            }),
            ("redo", |t| {
                t.canvas.undo();
                t.canvas.redo();
                t.add_point();
            }),
            ("AI edit", |t| {
                t.canvas.apply(&point_command(250.0)).expect("applied");
            }),
            ("machine", |t| {
                let p = locus_export::profile::find("lightburn", &[]);
                let panel = t.files.export.as_mut().expect("open");
                panel
                    .format
                    .clone_from(&p.as_ref().expect("built in").format);
                panel.profile = p;
            }),
            ("auto-fixes", |t| {
                t.files.export.as_mut().expect("open").fixed = true;
            }),
            ("gradients", |t| {
                t.settings.export_gradients = locus_export::GradientsAs::Lines;
            }),
        ];
        for (name, change) in changes {
            let mut canvas = AppState::default();
            canvas.apply_reporting(&point_command(200.0));
            let mut t = Threaded::new(canvas);
            let go = Threaded::hold();
            t.open();
            t.frames(5);
            change(&mut t);
            t.frames(2);
            assert!(t.says(background::PREPARING), "{name}");
            assert!(
                named(&t.nodes, "Export…").expect("button").1.is_disabled(),
                "{name}: not ready"
            );
            drop(go);
            t.finish();
            let panel = t.files.export.as_ref().expect("open");
            let fresh = prepare_as(
                t.canvas.document(),
                panel.fixed,
                panel.profile.as_ref(),
                &panel.format,
                t.settings.export_gradients,
            );
            assert_eq!(*t.files.shown().prepared(), fresh, "{name}");
        }
    }

    #[test]
    fn export_in_the_window_writes_the_drawing_as_it_is_now() {
        let mut t = Threaded::rectangle();
        t.open();
        t.finish();
        let go = Threaded::hold();
        t.press("Export…");
        t.frames(5);
        assert!(t.says(background::WRITING));
        assert!(named(&t.nodes, "Export…").expect("button").1.is_disabled());
        // Edited while it is written: that one is thrown away.
        t.add_point();
        drop(go);
        t.finish();
        assert!(t.files.export.is_none());
        let written = saved();
        assert_eq!(written.len(), 1);
        let panel_bytes = {
            let prepared = t.files.shown().prepared();
            let fresh = prepare_as(
                t.canvas.document(),
                false,
                locus_export::profile::find("generic-svg", &[]).as_ref(),
                "svg",
                t.settings.export_gradients,
            );
            assert_eq!(*prepared, fresh);
            let registry = locus_export::Registry::builtin();
            registry
                .get("svg")
                .expect("svg")
                .export(&fresh.model)
                .expect("written")
        };
        assert_eq!(written[0].1, panel_bytes.bytes);
    }

    #[test]
    fn cancel_esc_another_file_and_a_closed_window_write_nothing() {
        type Stop = fn(&mut Threaded);
        let stops: [(&str, Stop); 4] = [
            ("Cancel", |t| t.press("Cancel")),
            ("Esc", |t| t.escape()),
            ("another file", |t| {
                t.canvas.load(Document::new());
                t.frames(1);
            }),
            ("closed", |t| t.files.close_window()),
        ];
        // While preparing, then while writing; from File ▸ Export and from
        // the window.
        for (name, stop) in stops {
            for window in [false, true] {
                for writing in [false, true] {
                    let at = format!("{name}, window {window}, writing {writing}");
                    let mut t = Threaded::rectangle();
                    let go = if window {
                        if writing {
                            t.open();
                            t.finish();
                            let go = Threaded::hold();
                            t.press("Export…");
                            go
                        } else {
                            let go = Threaded::hold();
                            t.open();
                            go
                        }
                    } else if writing {
                        // Prepared and kept first, so the next work is the write.
                        t.open();
                        t.finish();
                        t.files.close_window();
                        t.settings.export_gradients = locus_export::GradientsAs::Gradient;
                        let go = Threaded::hold();
                        t.files.background.place(
                            &t.canvas,
                            background::Order {
                                format: "svg".to_owned(),
                                fix: false,
                                profile: locus_export::profile::find("generic-svg", &[]),
                                per_layer: false,
                                selection: None,
                                ask_first: true,
                                accepted: None,
                            },
                        );
                        go
                    } else {
                        let go = Threaded::hold();
                        t.export("svg");
                        go
                    };
                    t.frames(8);
                    assert!(t.files.busy(), "{at}");
                    // "another file" leaves a window open, to prepare the
                    // new one; nothing asked of the old one is written.
                    stop(&mut t);
                    drop(go);
                    t.finish();
                    assert_eq!(saved(), [], "{at}");
                    assert!(t.files.error.is_none(), "{at}");
                    if name != "another file" {
                        assert!(t.files.export.is_none(), "{at}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_second_request_waits_its_turn_and_is_the_one_written() {
        let mut t = Threaded::rectangle();
        let go = Threaded::hold();
        t.export("svg");
        t.frames(2);
        let before = PREPARED.get();
        t.export("dxf");
        t.frames(2);
        assert_eq!(PREPARED.get(), before, "one worker at a time");
        drop(go);
        t.finish();
        assert_eq!(saved(), [("dxf".to_owned(), t.direct("dxf"))]);
    }

    #[test]
    fn a_worker_that_dies_says_so_and_leaves_the_drawing() {
        for writing in [false, true] {
            let mut t = Threaded::rectangle();
            let drawing = t.canvas.document().clone();
            if writing {
                t.open();
                t.finish();
                work::test_hooks::DIE.set(true);
                t.press("Export…");
            } else {
                work::test_hooks::DIE.set(true);
                t.open();
            }
            t.finish();
            let said = if writing {
                "Could not write the export."
            } else {
                "Could not prepare the export."
            };
            assert_eq!(t.files.error.as_deref(), Some(said));
            // Not asked again and again: preparing closes the window. A
            // failed write leaves it, settings and all (#854).
            assert_eq!(t.files.export.is_some(), writing);
            assert!(!t.files.busy());
            assert_eq!(saved(), []);
            assert_eq!(t.canvas.document(), &drawing);
        }
    }

    /// A drag changes the drawing every frame: the open window prepares once
    /// it is over and the drawing has been still for a moment.
    #[test]
    fn the_window_waits_until_the_drawing_is_still() {
        let mut t = Threaded::rectangle();
        t.open();
        t.finish();
        for _ in 0..5 {
            t.add_point();
            t.frames(1);
            assert!(!t.files.working(), "not while it is changing");
            assert!(
                t.files.background.kept.is_none(),
                "nor is the old one shown"
            );
        }
        t.frames(4);
        t.finish();
        assert!(t.files.background.kept.is_some(), "once it is still");

        // With the button held it waits however long nothing moves.
        let down = |pressed| egui::Event::PointerButton {
            pos: egui::pos2(5.0, 5.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        t.frame_with(vec![
            egui::Event::PointerMoved(egui::pos2(5.0, 5.0)),
            down(true),
        ]);
        t.add_point();
        t.frames(10);
        assert!(!t.files.working() && t.files.background.kept.is_none());
        t.frame_with(vec![down(false)]);
        t.frames(1);
        t.finish();
        assert!(t.files.background.kept.is_some());
    }

    #[test]
    fn file_export_with_the_window_open_shows_it_in_that_format() {
        let mut t = Threaded::rectangle();
        t.open();
        t.finish();
        t.export("dxf");
        t.finish();
        let panel = t.files.export.as_ref().expect("still open");
        assert_eq!(panel.format, "dxf");
        assert_eq!(saved(), [], "nothing written past the window");
    }

    #[test]
    fn another_file_closes_the_export_window() {
        let mut t = Threaded::rectangle();
        t.open();
        t.finish();
        t.files.replace(&mut t.canvas, Document::new(), None, None);
        assert!(t.files.export.is_none());
    }

    #[test]
    fn png_after_svg_uses_the_same_result_until_the_drawing_changes() {
        let settings = Settings::default();
        let ctx = egui::Context::default();
        let mut canvas = AppState::default();
        assert!(canvas.choose_profile(Some("lightburn".into()), &settings));
        canvas.view.profile_offer = None;
        let mut files = FileIo::new(&ctx, None);
        files.begin_profile_export(&canvas, &settings);
        files.close_window();
        let before = PREPARED.get();
        files.open_export_png(&canvas, &settings);
        assert_eq!(PREPARED.get(), before, "used again");
        files.close_window();
        assert!(files.background.kept.is_some());

        // Gone as soon as the drawing is another, window or no window.
        canvas.apply_reporting(&point_command(10.0));
        files.advance(&canvas, &settings);
        assert!(files.background.kept.is_none(), "an edit");
        files.begin_profile_export(&canvas, &settings);
        files.close_window();
        canvas.load(Document::new());
        files.advance(&canvas, &settings);
        assert!(files.background.kept.is_none(), "another file");
    }
}

/// #928: what an earlier run left is offered, and each answer does what it
/// says.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod recovery_offer_tests {
    use super::*;
    use crate::testutil::Cleared as _;

    thread_local! {
        /// The copies another window was asked to open.
        static WINDOWS: std::cell::RefCell<Vec<PathBuf>> = const {
            std::cell::RefCell::new(Vec::new())
        };
    }

    struct Rig {
        ctx: egui::Context,
        files: FileIo,
        canvas: AppState,
        settings: Settings,
        nodes: Vec<(egui::accesskit::NodeId, egui::accesskit::Node)>,
        focus: Option<egui::accesskit::NodeId>,
        data: PathBuf,
        time: f64,
    }

    impl Rig {
        /// A start-up with one left-over copy of `sample.locus`.
        fn new(tag: &str) -> Self {
            let data =
                std::env::temp_dir().join(format!("locus-offer-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&data);
            let folder = data.join(recovery::FOLDER);
            std::fs::create_dir_all(&folder).unwrap();
            let text = locus_doc::file::save(&crate::demo::sketch()).unwrap();
            std::fs::write(folder.join("1.locus"), text).unwrap();
            let about = recovery::About {
                name: Some("sample.locus".to_owned()),
                path: None,
                written: recovery::unix_now(),
            };
            std::fs::write(
                folder.join("1.json"),
                serde_json::to_string(&about).unwrap(),
            )
            .unwrap();
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut files = FileIo::new(&ctx, None);
            files.new_window = |copy| {
                WINDOWS.with_borrow_mut(|w| w.push(copy.to_owned()));
                Ok(())
            };
            WINDOWS.with_borrow_mut(Vec::clear);
            let mut canvas = AppState::default();
            files.start_recovery(&ctx, &mut canvas, &data, None);
            let mut rig = Self {
                ctx,
                files,
                canvas,
                focus: None,
                settings: Settings::default(),
                nodes: Vec::new(),
                data,
                time: 0.0,
            };
            rig.frames(3);
            rig
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (files, canvas, settings) = (&mut self.files, &mut self.canvas, &mut self.settings);
            let out = self
                .ctx
                .run_ui(input, |ui| {
                    let ctx = ui.ctx().clone();
                    files.recovery_tick(&ctx, canvas);
                    files.update(&ctx, canvas, settings);
                })
                .cleared();
            if let Some(u) = out.platform_output.accesskit_update {
                self.focus = Some(u.focus);
                self.nodes = u.nodes;
            }
        }

        fn frames(&mut self, n: usize) {
            for _ in 0..n {
                self.frame(Vec::new());
            }
        }

        fn has(&self, label: &str) -> bool {
            self.nodes
                .iter()
                .any(|(_, n)| n.label() == Some(label) || n.value() == Some(label))
        }

        #[track_caller]
        fn press(&mut self, label: &str) {
            let id = self
                .nodes
                .iter()
                .find(|(_, n)| n.label() == Some(label))
                .map(|(id, _)| *id)
                .expect(label);
            self.frame(vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: id,
                    data: None,
                },
            )]);
            self.frames(3);
        }

        fn focused(&self) -> Option<&str> {
            let id = self.focus?;
            self.nodes.iter().find(|(n, _)| *n == id)?.1.label()
        }

        /// A second left-over copy, of a drawing never saved.
        fn second(&mut self) -> PathBuf {
            let folder = self.data.join(recovery::FOLDER);
            let copy = folder.join("2.locus");
            std::fs::copy(self.old(), &copy).unwrap();
            self.files.offered.push(recovery::leftover(copy.clone()));
            self.frames(3);
            copy
        }

        fn old(&self) -> PathBuf {
            self.data.join(recovery::FOLDER).join("1.locus")
        }

        fn copies(&self) -> usize {
            std::fs::read_dir(self.data.join(recovery::FOLDER))
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|x| x == "locus"))
                .count()
        }

        /// Close as `App::on_exit` does.
        fn close(&mut self) {
            self.files.finish_recovery(&self.canvas);
        }
    }

    thread_local! {
        static ADDRESSES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// #927: after a crash the window says so and offers the report, folded;
    /// nothing is opened until asked, and the address carries the text shown.
    #[test]
    fn the_report_is_shown_whole_and_sent_only_when_asked() {
        let mut r = Rig::new("report");
        ADDRESSES.with_borrow_mut(Vec::clear);
        r.files.open_address = |a| {
            ADDRESSES.with_borrow_mut(|v| v.push(a.to_owned()));
            Ok(())
        };
        assert!(r.has("Locus closed unexpectedly") && r.has("Report this problem"));
        assert!(!r.has("Report on GitHub"), "folded");
        r.press("Report this problem");
        r.frames(10);
        let text = r.files.report.as_ref().unwrap().text();
        assert!(r.has(&text), "the whole text is on screen");
        assert!(!text.contains("sample.locus"), "{text}");
        assert!(r.has("Locus sends nothing itself. Reports on GitHub are public."));
        assert!(ADDRESSES.with_borrow(Vec::is_empty));
        r.press("Report on GitHub");
        let want = r.files.report.as_ref().unwrap().address();
        assert_eq!(ADDRESSES.with_borrow(Clone::clone), [want]);
        r.press("Not now");
        assert!(!r.has("Report this problem"));
        assert!(r.old().exists(), "Not now keeps the copy");
    }

    /// Opening the only copy closes the window, unless the report is open.
    #[test]
    fn opening_the_work_keeps_an_unfolded_report() {
        let mut r = Rig::new("report-folded");
        r.press("Open sample.locus");
        assert!(!r.has("Report this problem"));
        let mut r = Rig::new("report-open");
        r.press("Report this problem");
        r.press("Open sample.locus");
        assert!(r.has("Report this problem") && r.has("Close"));
        assert!(r.has("Opened sample.locus."));
        r.press("Close");
        assert!(!r.has("Report this problem"));
    }

    #[test]
    fn a_problem_can_be_reported_by_hand() {
        let mut r = Rig::new("by-hand");
        r.press("Not now");
        r.files.report_a_problem(Some(r.data.clone()));
        r.frames(3);
        assert!(r.has("Report a problem") && r.has("Report on GitHub"));
        assert!(!r.has("Open sample.locus"));
        r.press("Close");
        assert!(!r.has("Report on GitHub"));
    }

    #[test]
    fn not_now_keeps_the_copy() {
        let mut r = Rig::new("later");
        assert!(r.has("Open sample.locus") && r.has("Discard sample.locus"));
        r.press("Not now");
        assert!(!r.has("Not now"));
        r.close();
        assert!(r.old().exists(), "offered again next time");
    }

    fn key(r: &mut Rig, key: egui::Key) {
        for pressed in [true, false] {
            r.frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        r.frames(3);
    }

    /// #946: after Not now or Esc, File brings the copy back.
    #[test]
    fn the_window_can_be_brought_back() {
        let mut r = Rig::new("back");
        assert!(r.has("Later: File > Unsaved work"));
        assert!(r.has("A copy of your work was kept."));
        r.press("Not now");
        assert_eq!(r.canvas.view.unsaved_work, 1);
        r.files.show_unsaved(&mut r.canvas);
        r.frames(3);
        assert!(r.has("Unsaved work found") && r.has("Open sample.locus"));
        assert!(!r.has("Report this problem"), "no crash report this way");
        assert_eq!(r.focused(), Some("Not now"));
        key(&mut r, egui::Key::Escape);
        assert!(!r.has("Open sample.locus"));
        r.files.show_unsaved(&mut r.canvas);
        r.frames(3);
        r.press("Open sample.locus");
        assert_eq!(r.canvas.view.unsaved_work, 0, "the entry goes");
    }

    /// #946: the report window closed while its text box had the keyboard
    /// left Esc dead in the next window.
    #[test]
    fn esc_closes_the_window_after_typing_in_the_report() {
        let mut r = Rig::new("stuck-esc");
        r.press("Report this problem");
        r.frames(10);
        let id = r
            .nodes
            .iter()
            .find(|(_, n)| n.role() == egui::accesskit::Role::MultilineTextInput)
            .map(|(id, _)| *id)
            .unwrap();
        r.frame(vec![egui::Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Focus,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: id,
                data: None,
            },
        )]);
        r.frame(vec![egui::Event::Text("made-up words".to_owned())]);
        r.frames(3);
        assert!(r.files.report_shown.typing, "the box has the keyboard");
        r.press("Not now");
        r.files.show_unsaved(&mut r.canvas);
        r.frames(3);
        assert!(r.has("Open sample.locus"));
        key(&mut r, egui::Key::Escape);
        assert!(!r.has("Open sample.locus"));
    }

    /// #946: an unfolded report doesn't open the next crash window unfolded;
    /// within a window it folds as usual, and Help always opens it.
    #[test]
    fn each_new_crash_window_starts_with_the_report_folded() {
        let mut r = Rig::new("fold");
        r.press("Report this problem");
        r.frames(10);
        assert!(r.has("Report on GitHub"));
        r.press("Report this problem");
        r.frames(10);
        assert!(!r.has("Report on GitHub"), "folds again");
        r.press("Report this problem");
        r.frames(10);
        r.press("Not now");
        // The next start, remembering what egui remembered.
        std::fs::copy(r.old(), r.data.join(recovery::FOLDER).join("3.locus")).unwrap();
        r.files.finish_recovery(&r.canvas);
        r.files = FileIo::new(&r.ctx, None);
        r.files.start_recovery(&r.ctx, &mut r.canvas, &r.data, None);
        r.frames(10);
        assert!(r.has("Report this problem"));
        assert!(!r.has("Report on GitHub"), "folded");
        r.press("Not now");
        for _ in 0..2 {
            r.files.report_a_problem(Some(r.data.clone()));
            r.frames(10);
            assert!(r.has("Report on GitHub"), "asked for, so unfolded");
            r.press("Report this problem");
            r.frames(10);
            r.press("Close");
        }
        r.close();
    }

    /// The count goes with the last copy discarded, and a copy opened in a
    /// new window, or held by another Locus, isn't offered again.
    #[test]
    fn what_is_gone_or_taken_is_not_offered() {
        let mut r = Rig::new("taken");
        r.press("Not now");
        let lock = recovery::claim(&r.old()).unwrap();
        r.files.show_unsaved(&mut r.canvas);
        r.frames(3);
        assert!(!r.has("Open sample.locus"), "another window has it");
        assert_eq!(r.canvas.view.unsaved_work, 0);
        drop(lock);
        r.files.show_unsaved(&mut r.canvas);
        r.frames(3);
        r.press("Discard sample.locus");
        r.press("Delete sample.locus for good");
        assert_eq!(r.canvas.view.unsaved_work, 0);

        let mut r = Rig::new("handed");
        r.canvas.load(crate::demo::sketch());
        r.files.name = Some("mine".to_owned());
        r.press("Open sample.locus");
        assert_eq!(WINDOWS.with_borrow(Vec::len), 1);
        r.files.show_unsaved(&mut r.canvas);
        r.frames(3);
        assert!(!r.has("Open sample.locus"), "the new window's now");
    }

    /// The File menu shows the entry with its count only while there is one.
    #[test]
    fn the_file_menu_counts_what_is_kept() {
        let mut r = Rig::new("menu");
        r.press("Not now");
        let menu = |r: &mut Rig| {
            r.time += 0.1;
            let input = egui::RawInput {
                time: Some(r.time),
                ..Default::default()
            };
            let (files, canvas, settings) = (&mut r.files, &mut r.canvas, &r.settings);
            let out = r
                .ctx
                .run_ui(input, |ui| files.file_menu(ui, canvas, settings))
                .cleared();
            out.platform_output.accesskit_update.map(|u| {
                u.nodes
                    .iter()
                    .filter_map(|(_, n)| n.label())
                    .find(|l| l.starts_with("Unsaved work"))
                    .map(str::to_owned)
            })
        };
        r.ctx.run_ui(egui::RawInput::default(), |_| {}).cleared();
        r.ctx.run_ui(egui::RawInput::default(), |_| {}).cleared();
        assert_eq!(menu(&mut r).unwrap().as_deref(), Some("Unsaved work (1)…"));
        recovery::discard(&r.old());
        r.ctx.run_ui(egui::RawInput::default(), |_| {}).cleared();
        r.ctx.run_ui(egui::RawInput::default(), |_| {}).cleared();
        assert_eq!(menu(&mut r).unwrap(), None, "read again as it opens");
    }

    /// Several drawings, a very long name and a long description: every
    /// button stays inside the window and the box keeps its height, in every
    /// theme.
    #[test]
    fn the_window_holds_its_shape_in_every_theme() {
        use egui::{Theme, ThemePreference};
        for (theme, high) in [
            (Theme::Light, false),
            (Theme::Dark, false),
            (Theme::Light, true),
            (Theme::Dark, true),
        ] {
            let mut r = Rig::new(&format!("themes-{theme:?}-{high}"));
            crate::fonts::install(&r.ctx);
            crate::theme::install(&r.ctx);
            r.ctx.set_theme(ThemePreference::from(theme));
            crate::theme::set_high_contrast(&r.ctx, high);
            r.second();
            let long = "a-very-long-drawing-name-".repeat(12) + ".locus";
            r.files.offered[0].about.name = Some(long.clone());
            r.press("Report this problem");
            r.frames(20);
            let at = |r: &Rig, label: &str| {
                r.nodes
                    .iter()
                    .find(|(_, n)| n.label().or(n.value()) == Some(label))
                    .and_then(|(_, n)| n.bounds())
                    .unwrap_or_else(|| panic!("no {label}"))
            };
            let what = format!("{theme:?} {high}");
            let edge = at(&r, "Not now").x1;
            for name in [long.as_str(), "Never saved"] {
                let (discard, open) = (
                    at(&r, &format!("Discard {name}")),
                    at(&r, &format!("Open {name}")),
                );
                assert!(
                    discard.x1 < open.x0 && open.x1 <= edge + 1.0,
                    "{what} {discard:?} {open:?} {edge}"
                );
                assert!((discard.y0 - open.y0).abs() < 1.0, "{what}");
            }
            let tall =
                |r: &Rig| at(r, "What the report says").y0 - at(r, "What were you doing?").y1;
            let before = tall(&r);
            r.files.report.as_mut().unwrap().doing = "a line of made-up text\n".repeat(80);
            r.frames(20);
            let after = tall(&r);
            assert!((after - before).abs() < 1.0, "{what} {before} {after}");
        }
    }

    /// Tab goes down the rows, Discard then Open, to the report and Not now.
    #[test]
    fn tab_goes_in_reading_order() {
        let mut r = Rig::new("tab");
        r.second();
        let mut seen = Vec::new();
        for _ in 0..7 {
            key(&mut r, egui::Key::Tab);
            seen.extend(r.focused().map(str::to_owned));
        }
        let from = seen
            .iter()
            .position(|s| s == "Discard sample.locus")
            .unwrap();
        seen.rotate_left(from);
        assert_eq!(
            seen[..4],
            [
                "Discard sample.locus",
                "Open sample.locus",
                "Discard Never saved",
                "Open Never saved"
            ],
            "{seen:?}"
        );
    }

    /// Discard asks first, with the keyboard on the safe answer.
    #[test]
    fn discard_asks_before_deleting() {
        let mut r = Rig::new("discard");
        r.press("Discard sample.locus");
        assert!(r.old().exists());
        assert_eq!(r.focused(), Some("Keep sample.locus"));
        r.press("Keep sample.locus");
        assert!(r.old().exists() && r.has("Discard sample.locus"));
        r.press("Discard sample.locus");
        r.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        r.frames(3);
        assert!(r.old().exists(), "Esc keeps it");
        assert!(r.has("Discard sample.locus") && r.has("Not now"));
        r.press("Discard sample.locus");
        r.press("Delete sample.locus for good");
        assert!(!r.old().exists());
        assert!(!r.has("Not now"), "nothing left to offer");
    }

    /// Opening one of several leaves the others on offer, and a drawing
    /// already here isn't replaced by the next one.
    #[test]
    fn the_others_stay_and_nothing_is_replaced() {
        let mut r = Rig::new("several");
        let second = r.second();
        r.press("Open sample.locus");
        assert!(r.has("Open Never saved"), "still on offer");
        assert!(r.has("Opened sample.locus. The others are still here."));
        let here = r.canvas.document().clone();
        r.press("Open Never saved");
        assert_eq!(WINDOWS.with_borrow(Clone::clone), vec![second.clone()]);
        assert!(r.canvas.document() == &here);
        r.close();
        assert!(second.exists(), "the new window's to remove");
    }

    /// A file opened by double-click stays; the copy gets its own window.
    #[test]
    fn an_opened_file_is_not_replaced() {
        let mut r = Rig::new("double");
        let file = r.data.join("mine.locus");
        std::fs::write(&file, locus_doc::file::save(&Document::new()).unwrap()).unwrap();
        r.files.open_startup_path(&mut r.canvas, file);
        r.frames(3);
        r.press("Open sample.locus");
        assert_eq!(r.files.doc_name(), "mine.locus");
        assert_eq!(WINDOWS.with_borrow(Vec::len), 1);
        assert!(r.old().exists());
        r.close();
    }

    /// Between opening and our first write, the old copy is still the only
    /// one: no other window is offered it.
    #[test]
    fn an_opened_copy_is_held_until_ours_is_written() {
        let mut r = Rig::new("held");
        r.press("Open sample.locus");
        let folder = r.data.join(recovery::FOLDER);
        assert!(r.old().exists());
        assert!(recovery::leftovers(&folder).is_empty());
        r.close();
    }

    /// A Locus started to open one copy: unsaved, copied again, and only its
    /// own copies are ever taken.
    #[test]
    fn a_window_started_for_a_copy_opens_it() {
        let mut r = Rig::new("asked");
        r.files.offered.clear();
        r.files.finish_recovery(&r.canvas);
        let ctx = egui::Context::default();
        let mut files = FileIo::new(&ctx, None);
        let outside = r.data.join("mine.locus");
        std::fs::copy(r.old(), &outside).unwrap();
        let mut canvas = AppState::default();
        files.start_recovery(&ctx, &mut canvas, &r.data, Some(outside.clone()));
        assert!(!files.started, "nothing was opened");
        assert!(files.offered.is_empty());
        files.finish_recovery(&canvas);
        let old = r.old();
        r.files = FileIo::new(&r.ctx, None);
        r.canvas = AppState::default();
        r.files
            .start_recovery(&r.ctx, &mut r.canvas, &r.data, Some(old));
        r.frames(2);
        assert!(r.files.dirty(&r.canvas), "not taken for saved");
        r.time += 6.0;
        r.frames(2);
        for _ in 0..500 {
            if !r.old().exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!r.old().exists() && outside.exists());
        assert_eq!(r.copies(), 1);
        r.close();
    }

    /// Opened work is unsaved, keeps its name, and has a copy of its own
    /// before the old one goes; closing with it still unsaved keeps that.
    #[test]
    fn an_opened_copy_is_unsaved_work() {
        let mut r = Rig::new("open");
        r.press("Open sample.locus");
        assert!(r.canvas.document() == &crate::demo::sketch());
        assert_eq!(r.files.doc_name(), "sample.locus");
        assert!(r.files.dirty(&r.canvas));
        assert!(r.old().exists(), "not before ours is written");
        r.time += 6.0;
        r.frames(2);
        for _ in 0..500 {
            if !r.old().exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!r.old().exists());
        assert_eq!(r.copies(), 1);
        r.close();
        assert_eq!(r.copies(), 1, "unsaved, and nobody discarded it");
    }

    /// "Don't save" removes the copy.
    #[test]
    fn discarding_the_work_removes_the_copy() {
        let mut r = Rig::new("dont");
        r.press("Open sample.locus");
        r.time += 6.0;
        r.frames(2);
        let ctx = r.ctx.clone();
        r.files.request(&ctx, &mut r.canvas, Action::New);
        r.frames(3);
        r.press("Don't save");
        r.close();
        assert_eq!(r.copies(), 0);
    }
}
