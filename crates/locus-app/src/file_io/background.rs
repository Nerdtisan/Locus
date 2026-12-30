// SPDX-License-Identifier: AGPL-3.0-or-later

//! Preparing and writing an export without holding up the UI (#837).
//!
//! [`FileIo::advance`] is the whole of it: each frame, and right after the
//! user asks for something, it takes in what the worker has finished, drops a
//! result the drawing has left behind, and starts the next piece. One worker
//! runs at a time, so there is never a second copy of the drawing on its way.
//! The worker only makes bytes: files are picked and saved here, so closing
//! Locus part way leaves none half written.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use locus_doc::{Document, EntityId};
use locus_export::prepare::Prepared;
use locus_export::{Exported, Exporter, GradientsAs, LeaveOut, MachineProfile};

use super::shown::{Inputs, Shown, draws_as_preview, gradients_for, leave_out_for};
use super::work::{Job, Poll};
use super::{Accepted, ExportPanel, FileIo, strip_ext};
use crate::settings::Settings;
use crate::state::AppState;
use crate::views::canvas::Preview;

/// How long a wait goes unsaid, so a small drawing never flashes a message.
/// The web build holds the UI while it works, so it says so at once.
const SHOW_AFTER: f64 = if cfg!(target_arch = "wasm32") {
    0.0
} else {
    0.25
};

/// How long asking for an export waits for the answer before drawing: a
/// small drawing is done by then, and behaves as if it had never left.
const QUICK: Duration = Duration::from_millis(50);

/// How long the drawing must have been left alone before the open Export
/// window prepares it again: a drag changes it every frame.
const STILL_FOR: f64 = 0.3;

pub(super) const PREPARING: &str = "Preparing…";
pub(super) const WRITING: &str = "Writing…";

/// An export the user asked for and doesn't have yet.
#[derive(Debug, Clone)]
pub(super) struct Order {
    pub(super) format: String,
    /// Auto-fixes applied.
    pub(super) fix: bool,
    pub(super) profile: Option<MachineProfile>,
    pub(super) per_layer: bool,
    /// PNG of the selection only: what was selected.
    pub(super) selection: Option<BTreeSet<EntityId>>,
    /// Asked for with no window (File ▸ Export): one opens if there is
    /// anything to say first.
    pub(super) ask_first: bool,
    /// "Export anyway", as ticked.
    pub(super) accepted: Option<Accepted>,
}

/// What the writing worker made.
#[derive(Debug)]
enum Written {
    One(Exported),
    /// (file name, bytes), one per layer (#291).
    Layers(Vec<(String, Vec<u8>)>),
}

#[derive(Debug)]
enum Worker {
    Prepare(Job<Shown>),
    Write {
        job: Job<Result<Written, String>>,
        /// The order it is for; a later or cancelled one doesn't get it.
        id: u64,
        of: Rc<Shown>,
    },
}

#[derive(Debug, Default)]
pub(super) struct Background {
    ctx: egui::Context,
    worker: Option<Worker>,
    /// The last export prepared, kept after its window closes so the next
    /// format is quick. Dropped as soon as the drawing is another.
    pub(super) kept: Option<Rc<Shown>>,
    /// The canvas's (document, scene) counts when `kept` was last compared
    /// with the drawing in full.
    seen: (u64, u64),
    /// When the drawing was last seen to change, until it has been still for
    /// [`STILL_FOR`].
    changed_at: Option<f64>,
    order: Option<(u64, u64, Order)>,
    orders: u64,
    /// When the wait was first seen, for [`SHOW_AFTER`].
    since: Option<f64>,
    /// A worker making the preview ended without an answer (#877).
    preview_died: bool,
    /// The preview last made, and what from (#932): the same again is shown
    /// without preparing it again.
    previewed: Option<Previewed>,
    /// Since when the preview has been out of date, for [`SHOW_AFTER`].
    stale_since: Option<f64>,
    /// The pass that asked for the frame saying so (the web build's work
    /// runs only once that frame has been drawn).
    said_on: Option<u64>,
}

#[derive(Debug)]
struct Previewed {
    doc: Arc<Document>,
    profile: Option<MachineProfile>,
    /// The rule it was made by (#877).
    leave_out: LeaveOut,
    preview: Box<Preview>,
}

impl Background {
    pub(super) fn new(ctx: &egui::Context) -> Self {
        Self {
            ctx: ctx.clone(),
            ..Self::default()
        }
    }

    pub(super) fn order(&self) -> Option<&Order> {
        self.order.as_ref().map(|(_, _, o)| o)
    }

    /// Ask for `order`, replacing any other.
    pub(super) fn place(&mut self, canvas: &AppState, order: Order) {
        self.orders += 1;
        self.since = None;
        self.order = Some((self.orders, canvas.doc.generation, order));
    }

    /// Cancel: what the worker is on is thrown away when it arrives.
    pub(super) fn abandon(&mut self) {
        self.order = None;
        self.since = None;
    }

    /// Drop the kept result if it is not of the drawing as it is now. The
    /// full comparison costs a few milliseconds on a large drawing, so it is
    /// made when the canvas's counts have moved, or when `surely`.
    pub(super) fn forget_changed(&mut self, canvas: &AppState, surely: bool) {
        let now = (canvas.doc.generation, canvas.doc.scene_stamp);
        if !surely {
            if now == self.seen {
                return;
            }
            self.changed_at = Some(self.ctx.input(|i| i.time));
        }
        self.seen = now;
        if self
            .kept
            .as_ref()
            .is_some_and(|k| k.from.as_ref().is_none_or(|f| *f.doc != *canvas.document()))
        {
            self.kept = None;
        }
    }

    /// The preview made before, if it is of the drawing and the choices as
    /// they are now.
    fn previewed_now(&self, canvas: &AppState) -> Option<&Preview> {
        let wanted = &canvas.view.machine_profile;
        let rule = leave_out_for("", wanted.as_ref(), canvas.view.leave_out_covered);
        self.previewed
            .as_ref()
            .filter(|p| p.profile == *wanted && p.leave_out == rule && *p.doc == *canvas.document())
            .map(|p| &*p.preview)
    }

    /// True while the drawing is still being changed: preparing it now would
    /// only be thrown away, and the work would be in the drag's way.
    fn changing(&mut self) -> bool {
        let Some(at) = self.changed_at else {
            return false;
        };
        let (now, down) = self.ctx.input(|i| (i.time, i.pointer.any_down()));
        let left = STILL_FOR - (now - at);
        if !down && left <= 0.0 {
            self.changed_at = None;
            return false;
        }
        // Letting go of the button asks for a frame by itself.
        if !down {
            self.ctx
                .request_repaint_after(Duration::from_secs_f64(left));
        }
        true
    }

    /// The line to show about the wait, once it is long enough to mention:
    /// what was said, if it was.
    pub(super) fn waiting(&mut self, ui: &mut egui::Ui) -> Option<&'static str> {
        let text = match self.worker {
            Some(Worker::Write { id, .. }) if self.order.as_ref().is_some_and(|o| o.0 == id) => {
                WRITING
            }
            _ => PREPARING,
        };
        let now = ui.input(|i| i.time);
        let since = *self.since.get_or_insert(now);
        if now - since < SHOW_AFTER {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(SHOW_AFTER - (now - since)));
            return None;
        }
        ui.horizontal(|ui| {
            ui.spinner();
            let label = ui.label(text);
            // Said without the focus moving (#642).
            crate::theme::say_live(
                ui.ctx(),
                label.id,
                text.to_owned(),
                egui::accesskit::Live::Polite,
            );
        });
        match &mut self.worker {
            Some(Worker::Prepare(job)) => job.said(),
            Some(Worker::Write { job, .. }) => job.said(),
            None => {}
        }
        Some(text)
    }

    pub(super) fn quiet(&mut self) {
        self.since = None;
    }
}

/// The writer's part, run on the worker.
fn write(
    exporter: &dyn Exporter,
    prepared: &Prepared,
    selection: Option<&BTreeSet<EntityId>>,
    per_layer: bool,
    stem: &str,
) -> Result<Written, String> {
    let part;
    let model = match selection {
        Some(keep) => {
            part = prepared.model.only(keep);
            &part
        }
        None => &prepared.model,
    };
    let export = |model| {
        exporter
            .export(model)
            .map_err(|e| format!("Export failed: {e}."))
    };
    if !per_layer {
        return export(model).map(Written::One);
    }
    let files = locus_export::split_layers(model);
    if files.is_empty() {
        return Err("No layer has anything to export.".to_owned());
    }
    let names = locus_export::file_names(stem, &files, exporter.extension());
    files
        .iter()
        .zip(names)
        .map(|(f, name)| export(&f.model).map(|done| (name, done.bytes)))
        .collect::<Result<_, _>>()
        .map(Written::Layers)
}

#[cfg(test)]
thread_local! {
    /// What would have been saved, (extension or file name, bytes): tests
    /// have no save dialog.
    pub(super) static SAVED: std::cell::RefCell<Vec<(String, Vec<u8>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The next save window is cancelled.
    pub(super) static CANCEL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A per-layer export is really written, into this folder, with this
    /// answer to "Replace existing files?".
    pub(super) static FOLDER: std::cell::RefCell<Option<(std::path::PathBuf, bool)>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn intercepted(written: &Written) -> Option<bool> {
    if CANCEL.take() {
        return Some(false);
    }
    if matches!(written, Written::Layers(_)) && FOLDER.with_borrow(Option::is_some) {
        return None;
    }
    SAVED.with_borrow_mut(|saved| match written {
        Written::One(done) => saved.push((done.extension.clone(), done.bytes.clone())),
        Written::Layers(files) => saved.extend(files.iter().cloned()),
    });
    Some(true)
}

#[cfg(not(any(test, target_arch = "wasm32")))]
fn intercepted(_: &Written) -> Option<bool> {
    None
}

#[cfg(test)]
#[allow(clippy::expect_used)]
impl FileIo {
    /// The export prepared last.
    pub(super) fn shown(&self) -> &Shown {
        self.background.kept.as_deref().expect("prepared")
    }

    pub(super) fn shown_mut(&mut self) -> &mut Shown {
        Rc::make_mut(self.background.kept.as_mut().expect("prepared"))
    }

    /// Is a worker on something?
    pub(super) fn working(&self) -> bool {
        self.background.worker.is_some()
    }

    pub(super) fn busy(&self) -> bool {
        self.background.worker.is_some()
            || self.background.order.is_some()
            || (self.export.is_some() && self.background.kept.is_none())
    }
}

impl FileIo {
    /// The result kept, if preparing for `format` would make it again.
    pub(super) fn kept_for(
        &self,
        settings: &Settings,
        format: &str,
        fix: bool,
        profile: Option<&MachineProfile>,
        leave_out: bool,
    ) -> Option<Rc<Shown>> {
        let kept = self.background.kept.as_ref()?;
        let from = kept.from.as_ref()?;
        // The drawing itself is `forget_changed`'s to look after.
        from.same_options(
            fix,
            profile,
            gradients_for(format, settings.export_gradients),
            leave_out_for(format, profile, leave_out),
            self.checks.as_ref(),
        )
        .then(|| kept.clone())
    }

    /// Bring a Machine preview that is out of date up to it from what the
    /// worker made (#877, #932). Until then it keeps what it has, and says
    /// so once that has taken longer than a moment.
    pub(super) fn update_preview(&mut self, canvas: &mut AppState) {
        let background = &mut self.background;
        if !canvas.view.machine_on {
            background.previewed = None;
        }
        if std::mem::take(&mut background.preview_died) && canvas.view.machine_on {
            canvas.clear_machine();
            canvas.view.machine_notes = vec!["Could not prepare the preview.".to_owned()];
        }
        // Not under a held button: nothing is compared during a drag.
        let down = background.ctx.input(|i| i.pointer.any_down());
        if canvas.view.machine_stale
            && !down
            && background.worker.is_none()
            && let Some(preview) = background.previewed_now(canvas)
        {
            canvas.show_machine(preview);
            background.ctx.request_repaint();
        }
        if !canvas.view.machine_stale {
            background.stale_since = None;
            background.said_on = None;
            canvas.view.machine_updating = false;
            canvas.view.machine_says = false;
            return;
        }
        let (now, pass) = (
            background.ctx.input(|i| i.time),
            background.ctx.cumulative_pass_nr(),
        );
        let since = *background.stale_since.get_or_insert(now);
        if now - since < SHOW_AFTER {
            background
                .ctx
                .request_repaint_after(Duration::from_secs_f64(SHOW_AFTER - (now - since)));
            return;
        }
        if !canvas.view.machine_updating {
            canvas.view.machine_updating = true;
            background.ctx.request_repaint();
        }
        // Nothing starts under a held button, so there is nothing to say
        // until it is let go, unless a job is already running.
        let says = !down || background.worker.is_some();
        if canvas.view.machine_says != says {
            canvas.view.machine_says = says;
            background.ctx.request_repaint();
        }
        // The web build works on the UI thread: only after a frame has been
        // drawn saying so. Threads ignore this.
        if let Some(Worker::Prepare(job)) = &mut background.worker {
            match background.said_on {
                Some(at) if pass > at => job.said(),
                Some(_) => {}
                None => background.said_on = Some(pass),
            }
            if cfg!(target_arch = "wasm32") {
                background.ctx.request_repaint();
            }
        }
    }

    /// [`Self::advance`] and [`Self::update_preview`] once the canvas has
    /// had its turn, so that its edits are not left for the next input.
    pub(crate) fn drive_preview(&mut self, canvas: &mut AppState, settings: &Settings) {
        if canvas.view.machine_stale {
            self.advance(canvas, settings);
        }
        self.update_preview(canvas);
    }

    /// Cancel, or the Export window closed.
    pub(super) fn close_window(&mut self) {
        self.deferred.cancel_window();
        self.export = None;
        self.background.abandon();
    }

    /// Take in what is done and start what is wanted next.
    pub(super) fn advance(&mut self, canvas: &AppState, settings: &Settings) {
        if self
            .background
            .order
            .as_ref()
            .is_some_and(|(_, file, _)| *file != canvas.doc.generation)
        {
            // Another file: nothing asked of the old one is written.
            self.background.abandon();
        }
        self.background.forget_changed(canvas, false);
        // Each turn takes a finished piece in or starts one.
        loop {
            if !self.take_in(canvas, settings) {
                return;
            }
            if self.background.worker.is_none() && !self.start(canvas, settings) {
                return;
            }
        }
    }

    /// What the worker has finished. False while it is still at work.
    fn take_in(&mut self, canvas: &AppState, settings: &Settings) -> bool {
        let Some(worker) = self.background.worker.as_mut() else {
            return true;
        };
        match worker {
            Worker::Prepare(job) => match job.poll() {
                Poll::Waiting => return false,
                Poll::Done(shown) => {
                    // A late answer, of a drawing since changed, is dropped.
                    let of_this = shown
                        .from
                        .as_ref()
                        .is_some_and(|f| *f.doc == *canvas.document());
                    if of_this
                        && let Some(full) = &shown.prepared().searched
                        && canvas.check_regions(full)
                    {
                        // A frame for the correction, and for saying it.
                        self.background.ctx.request_repaint();
                    }
                    if of_this
                        && let Some(from) = &shown.from
                        && let (Some(wanted), Some(preview)) = (&from.preview, &shown.preview)
                    {
                        self.background.previewed = Some(Previewed {
                            doc: from.doc.clone(),
                            profile: (**wanted).clone(),
                            leave_out: from.leave_out,
                            preview: preview.clone(),
                        });
                    }
                    // Kept for the Export window; one made only for the
                    // preview never takes the place of the window's.
                    let asked = match (self.background.order(), &self.export) {
                        (Some(o), _) => Some((&o.format, o.fix, &o.profile)),
                        (None, Some(p)) => Some((&p.format, p.fixed, &p.profile)),
                        (None, None) => None,
                    };
                    let keep = match asked {
                        Some((format, fix, profile)) => shown.from.as_ref().is_some_and(|f| {
                            let ticked = canvas.view.leave_out_covered;
                            f.same_options(
                                fix,
                                profile.as_ref(),
                                gradients_for(format, settings.export_gradients),
                                leave_out_for(format, profile.as_ref(), ticked),
                                self.checks.as_ref(),
                            )
                        }),
                        // For a quick export after it.
                        None => canvas.view.machine_stale,
                    };
                    if keep && of_this {
                        self.background.seen = (canvas.doc.generation, canvas.doc.scene_stamp);
                        self.background.kept = Some(Rc::new(shown));
                    }
                    self.background.said_on = None;
                }
                Poll::Died => {
                    // Asking again would only die again: stop here.
                    self.background.preview_died = canvas.view.machine_stale;
                    if self.export.is_some() || self.background.order.is_some() {
                        self.close_window();
                        self.error = Some("Could not prepare the export.".to_owned());
                    }
                }
            },
            Worker::Write { job, id, of } => {
                let done = job.poll();
                if matches!(done, Poll::Waiting) {
                    return false;
                }
                let id = *id;
                let of = Rc::clone(of);
                let ours = self.background.order.as_ref().is_some_and(|o| o.0 == id);
                // Edited while it was being written: the order stands, and is
                // filled from the drawing as it is now.
                let of_this = of
                    .from
                    .as_ref()
                    .is_some_and(|f| *f.doc == *canvas.document());
                let order = self.background.order().filter(|_| ours).cloned();
                if !of_this {
                    // Never filled from the old one again.
                    self.background.forget_changed(canvas, true);
                }
                match (done, order) {
                    (Poll::Done(result), Some(order)) if of_this => {
                        self.background.worker = None;
                        self.background.abandon();
                        let saved = match result {
                            Ok(written) => self.save_export(&order.format, written),
                            Err(msg) => {
                                self.error = Some(msg);
                                false
                            }
                        };
                        // No window showed the note on colours the file
                        // doesn't have, so it follows the news (#889).
                        if saved && order.ask_first {
                            self.say_lost_fills(&order, &of);
                        }
                        // Saved, the window is done with. Cancelled or
                        // failed, it comes back as it was (#854).
                        if !order.ask_first {
                            if saved {
                                self.export = None;
                            } else {
                                self.export_front = true;
                            }
                        }
                    }
                    (Poll::Died, Some(order)) => {
                        self.background.abandon();
                        self.error = Some("Could not write the export.".to_owned());
                        self.export_front = !order.ask_first;
                    }
                    _ => {}
                }
            }
        }
        self.background.worker = None;
        true
    }

    fn say_lost_fills(&mut self, order: &Order, shown: &Shown) {
        let keep = order.selection.as_ref();
        self.left_out = super::left_out(&order.format, &shown.model, keep);
    }

    /// The order is finished with, and so is the window it came from.
    fn filled(&mut self, order: &Order) {
        self.background.abandon();
        if !order.ask_first {
            self.export = None;
        }
    }

    /// The writer for `format`, with the settings it takes.
    pub(super) fn writer(
        &self,
        format: &str,
        settings: &Settings,
    ) -> Option<std::sync::Arc<dyn locus_export::Exporter>> {
        let writer = self.exporters.shared(format)?;
        if format == "pdf" {
            let compress = settings.export_pdf_compress;
            return Some(std::sync::Arc::new(locus_export::PdfExporter { compress }));
        }
        Some(writer)
    }

    /// Start what the order, or else the window, is waiting for, or else
    /// Machine preview. False when there is nothing to start.
    fn start(&mut self, canvas: &AppState, settings: &Settings) -> bool {
        let order = self.background.order().cloned();
        let asked = match (&order, &self.export) {
            (Some(o), _) => Some((o.format.clone(), o.fix, o.profile.clone())),
            (None, Some(p)) => Some((p.format.clone(), p.fixed, p.profile.clone())),
            (None, None) => None,
        };
        let ticked = canvas.view.leave_out_covered;
        if let Some((format, fix, profile)) = asked {
            let Some(shown) = self.kept_for(settings, &format, fix, profile.as_ref(), ticked)
            else {
                // An export asked for is made at once; the window's own waits.
                if order.is_none() && self.background.changing() {
                    return false;
                }
                let gradients = gradients_for(&format, settings.export_gradients);
                let rule = leave_out_for(&format, profile.as_ref(), ticked);
                let wanted = &canvas.view.machine_profile;
                let preview = (canvas.view.machine_stale
                    && draws_as_preview(fix, gradients, rule, profile.as_ref(), wanted.as_ref()))
                .then(|| Box::new(wanted.clone()));
                // The old one goes first: one copy at a time.
                self.background.kept = None;
                let mut job = self.prepare(canvas, fix, profile, gradients, rule, preview);
                job.wait(QUICK);
                self.background.worker = Some(Worker::Prepare(job));
                return true;
            };
            if let Some(order) = order {
                return self.fill(order, shown, settings);
            }
        }
        // Machine preview (#932): not while a button is held, and not to
        // make again what is at hand.
        if !canvas.view.machine_stale
            || self.background.preview_died
            || self.background.ctx.input(|i| i.pointer.any_down())
            || self.background.previewed_now(canvas).is_some()
        {
            return false;
        }
        let wanted = canvas.view.machine_profile.clone();
        let rule = leave_out_for("", wanted.as_ref(), ticked);
        let job = self.prepare(
            canvas,
            false,
            wanted.clone(),
            GradientsAs::Gradient,
            rule,
            Some(Box::new(wanted)),
        );
        // Not waited for: the old paths are still on show.
        self.background.worker = Some(Worker::Prepare(job));
        true
    }

    /// Prepare an export of a copy of the drawing on the worker.
    fn prepare(
        &self,
        canvas: &AppState,
        fix: bool,
        profile: Option<MachineProfile>,
        gradients: GradientsAs,
        leave_out: LeaveOut,
        preview: Option<Box<Option<MachineProfile>>>,
    ) -> Job<Shown> {
        let inputs = Inputs {
            doc: Arc::new(canvas.document().clone()),
            fix,
            profile,
            gradients,
            leave_out,
            preview,
            checks: self.checks.clone(),
        };
        Job::start(&self.background.ctx, move || inputs.make())
    }

    /// The prepared export for `order` is here: write it, or say why not.
    fn fill(&mut self, order: Order, shown: Rc<Shown>, settings: &Settings) -> bool {
        let format = order.format.clone();
        if order.ask_first {
            // A file with gradients asks "Gradients as" first (#649).
            let asks = shown.gradients > 0 && matches!(format.as_str(), "svg" | "pdf");
            // With covered lines the window also holds the choice about
            // them (#877), so an export never leaves them out unseen.
            let found = !shown.report.issues.is_empty() || !shown.extra.is_empty();
            if found || shown.covered > 0 || asks {
                self.background.abandon();
                self.open_window(order.format, order.profile, false, order.per_layer);
                return false;
            }
        } else {
            let blocked = shown.blocked() || shown.extra.iter().any(|f| f.error);
            // A tick given for other errors doesn't carry over.
            let agreed =
                order.accepted.as_ref() == Some(&Accepted::of(&format, &shown, &shown.extra));
            if locus_export::stops_export(blocked, agreed) {
                self.background.abandon();
                return false;
            }
        }
        if self.deferred.is(&format) {
            self.background.abandon();
            match order.selection {
                Some(keep) => self.start_job(&format, &shown.model.only(&keep)),
                None => self.start_job(&format, &shown.model),
            }
            if !order.ask_first {
                self.deferred.keep_window();
            }
            return false;
        }
        let Some(exporter) = self.writer(&format, settings) else {
            self.filled(&order);
            self.error = Some("That export format is not available.".to_owned());
            return false;
        };
        let prepared = shown.prepared();
        let stem = self
            .name
            .as_deref()
            .map_or("untitled", strip_ext)
            .to_owned();
        let (selection, per_layer) = (order.selection, order.per_layer);
        let mut job = Job::start(&self.background.ctx, move || {
            write(
                exporter.as_ref(),
                &prepared,
                selection.as_ref(),
                per_layer,
                &stem,
            )
        });
        job.wait(QUICK);
        let id = self.background.orders;
        self.background.worker = Some(Worker::Write { job, id, of: shown });
        true
    }

    /// Open the Export window; it shows what is prepared for it.
    pub(super) fn open_window(
        &mut self,
        format: String,
        profile: Option<MachineProfile>,
        picker: bool,
        per_layer: bool,
    ) {
        self.export_front = true;
        self.export = Some(ExportPanel {
            format,
            fixed: false,
            drawn: Default::default(),
            profile,
            picker,
            to_machine: false,
            per_layer,
            accepted: None,
            wait: Default::default(),
        });
    }

    /// The small window for an export asked for without one (#837).
    pub(super) fn export_wait_message(&mut self, ctx: &egui::Context) {
        if !self.background.order().is_some_and(|o| o.ask_first) {
            return;
        }
        // Nothing at all for a short wait.
        let now = ctx.input(|i| i.time);
        let since = *self.background.since.get_or_insert(now);
        if now - since < SHOW_AFTER {
            ctx.request_repaint_after(Duration::from_secs_f64(SHOW_AFTER - (now - since)));
            return;
        }
        let mut cancel = false;
        crate::dialog::Dialog::new("Export")
            .short()
            .show(ctx, |ui| {
                super::wait::waiting_line(ui, &mut self.background);
                let kind = crate::dialog::Confirm::Primary;
                // Esc answers too.
                cancel = crate::dialog::footer(ui, "Cancel", "", kind, Ok(())).is_some();
            });
        if cancel {
            self.background.abandon();
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn save_export(&mut self, format: &str, written: Written) -> bool {
        use super::web::Web;
        let stem = self.name.as_deref().map_or("untitled", strip_ext);
        match written {
            Written::One(done) => {
                Web::download(
                    &format!("{stem}.{}", done.extension),
                    &done.bytes,
                    &done.mime,
                );
                self.done = Some(format!(
                    "Exported {}: the browser is downloading the file",
                    format.to_uppercase()
                ));
            }
            Written::Layers(files) => match locus_export::zip(&files) {
                Ok(bytes) => {
                    Web::download(&format!("{stem}.zip"), &bytes, "application/zip");
                    self.done = Some(format!(
                        "Exported {} files as one zip: the browser is downloading it",
                        files.len()
                    ));
                }
                Err(e) => {
                    self.error = Some(format!("Export failed: {e}."));
                    return false;
                }
            },
        }
        true
    }

    /// Desktop: pick where, ask before replacing files, write each atomically.
    #[cfg(not(target_arch = "wasm32"))]
    fn save_export(&mut self, format: &str, written: Written) -> bool {
        // Tests' stand-in for the save windows says the news they would.
        if let Some(saved) = intercepted(&written) {
            if saved {
                self.done = Some(match &written {
                    Written::One(_) => format!("Exported {}", format.to_uppercase()),
                    Written::Layers(files) => format!("Exported {} files", files.len()),
                });
            }
            return saved;
        }
        match written {
            Written::One(done) => {
                let stem = self.name.as_deref().map_or("untitled", strip_ext);
                let filter = format!("{} file", format.to_uppercase());
                let Some(path) = super::pick_save(
                    &format!("{stem}.{}", done.extension),
                    &done.extension,
                    &filter,
                ) else {
                    return false;
                };
                match super::write_atomic(&path, &done.bytes) {
                    Ok(()) => self.done = Some(format!("Exported {}", format.to_uppercase())),
                    Err(msg) => {
                        self.error = Some(msg);
                        return false;
                    }
                }
                true
            }
            Written::Layers(files) => self.save_layers(&files),
        }
    }
}
