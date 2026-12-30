// SPDX-License-Identifier: AGPL-3.0-or-later

//! Opening a drawing without holding up the UI (#1041).
//!
//! Reading it, making its sketcher and building its first scene are one
//! [`Job`]. Until the answer is in, the drawing on show takes no input, is
//! not saved and is not written to by plugins or an AI client
//! ([`FileIo::is_opening`]); it is replaced only by a drawing that opened.

use std::time::Duration;

use locus_doc::Sketcher;
use locus_doc::file::Loaded;

use super::FileIo;
use super::work::{Job, Poll};
use crate::scene::Scene;
use crate::state::AppState;

/// As for an export (#837): a wait shorter than this goes unsaid. The web
/// build holds the UI while it works, so it says so at once.
const SHOW_AFTER: f64 = if cfg!(target_arch = "wasm32") {
    0.0
} else {
    0.25
};

/// How long asking to open waits for the answer before drawing: a small
/// drawing is open by then, and behaves as if it had never left.
const QUICK: Duration = Duration::from_millis(50);

const OPENING: &str = "Opening…";

/// A drawing ready to be shown.
pub(super) struct Opened {
    pub(super) sketcher: Sketcher,
    pub(super) scene: Scene,
    pub(super) note: Option<String>,
    /// Pictures a recovery copy could not bring back.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) missing: locus_doc::stored::Missing,
}

/// What a worker reads a drawing into.
pub(super) struct Read {
    pub(super) loaded: Loaded,
    pub(super) note: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) missing: locus_doc::stored::Missing,
}

/// Where the drawing being opened comes from, and so what follows.
#[derive(Debug)]
pub(super) enum From {
    #[cfg(not(target_arch = "wasm32"))]
    File(std::path::PathBuf),
    /// Unsaved work brought back (#928).
    #[cfg(not(target_arch = "wasm32"))]
    Copy {
        left: Box<super::recovery::Leftover>,
        lock: std::fs::File,
        /// What to call it once it is here, where it is told.
        told: Option<String>,
    },
    /// Picked in the browser.
    #[cfg(target_arch = "wasm32")]
    Picked(String),
    /// The browser's autosave.
    #[cfg(target_arch = "wasm32")]
    Restored,
}

#[derive(Debug)]
pub(super) struct Opening {
    job: Job<Result<Opened, String>>,
    from: From,
    /// When the wait was first drawn over, for [`SHOW_AFTER`].
    since: Option<f64>,
    /// The frame the sign was first drawn on.
    drawn: Option<u64>,
}

impl FileIo {
    /// Is a drawing on its way in?
    pub(crate) fn is_opening(&self) -> bool {
        self.opening.is_some()
    }

    /// Open what `read` reads, off the UI thread. A second open while one
    /// is on its way is ignored.
    pub(super) fn start_opening(
        &mut self,
        canvas: &mut AppState,
        from: From,
        read: impl FnOnce() -> Result<Read, String> + Send + 'static,
    ) {
        if self.opening.is_some() {
            return;
        }
        // Nothing of the drawing on show is on its way out meanwhile.
        self.close_window();
        self.background.abandon();
        let construction = canvas.view.display.construction;
        let mut job = Job::start(&self.ctx, move || {
            let read = read()?;
            let sketcher = Sketcher::open(read.loaded);
            let scene = crate::state::built_scene(&sketcher, &Default::default(), construction);
            Ok(Opened {
                sketcher,
                scene,
                note: read.note,
                #[cfg(not(target_arch = "wasm32"))]
                missing: read.missing,
            })
        });
        job.wait(QUICK);
        self.opening = Some(Opening {
            job,
            from,
            since: None,
            drawn: None,
        });
        self.take_opened(canvas);
        if self.is_opening() {
            crate::dialog::hold_input(&self.ctx, true);
        }
    }

    /// Take the drawing in once it is ready. Called every frame.
    pub(super) fn take_opened(&mut self, canvas: &mut AppState) {
        let Some(opening) = &mut self.opening else {
            return;
        };
        let answer = match opening.job.poll() {
            Poll::Waiting => return,
            Poll::Done(answer) => answer,
            Poll::Died => Err("Could not open the file.".to_owned()),
        };
        let Some(Opening { from, .. }) = self.opening.take() else {
            return;
        };
        crate::dialog::hold_input(&self.ctx, false);
        self.opened_from(canvas, from, answer);
        self.ctx.request_repaint();
    }

    /// The sign that a drawing is being opened, once it has taken long
    /// enough to notice.
    pub(super) fn opening_sign(&mut self, ctx: &egui::Context) {
        let Some(opening) = &mut self.opening else {
            return;
        };
        let now = ctx.input(|i| i.time);
        let since = *opening.since.get_or_insert(now);
        if now - since < SHOW_AFTER {
            ctx.request_repaint_after(Duration::from_secs_f64(SHOW_AFTER - (now - since)));
            return;
        }
        crate::dialog::Dialog::new("Open").short().show(ctx, |ui| {
            // Nothing to confirm or close: Esc is read, and does nothing.
            let _ = crate::dialog::closes(ui);
            ui.horizontal(|ui| {
                ui.spinner();
                let label = ui.label(OPENING);
                // Said without the focus moving (#642).
                crate::theme::say_live(
                    ui.ctx(),
                    label.id,
                    OPENING.to_owned(),
                    egui::accesskit::Live::Polite,
                );
            });
        });
        // A window's first pass only sizes it: the work, which holds the web
        // build up, waits for the frame after.
        let frame = ctx.cumulative_frame_nr();
        if frame > *opening.drawn.get_or_insert(frame) {
            opening.job.said();
        }
        ctx.request_repaint_after(Duration::from_millis(50));
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::super::work::test_hooks::{HOLD, THREADED};
    use super::*;
    use crate::testutil::Cleared as _;
    use locus_doc::{Command, Document, Geom};
    use locus_geom::Vec2;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{Sender, channel};

    fn folder(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locus-app-open-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn add(canvas: &mut AppState, x: f64) {
        canvas.apply_reporting(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point {
                pos: Vec2::new(x, 0.0),
            },
        });
    }

    fn written(path: &Path, points: usize) -> String {
        let mut canvas = AppState::default();
        canvas.load(Document::new());
        for i in 0..points {
            add(&mut canvas, i as f64);
        }
        let text = locus_doc::file::save(canvas.document()).unwrap();
        std::fs::write(path, &text).unwrap();
        text
    }

    /// Hold the next worker until the sender is used.
    fn held() -> Sender<()> {
        THREADED.set(true);
        let (go, wait) = channel();
        HOLD.set(Some(wait));
        go
    }

    #[track_caller]
    fn finish(files: &mut FileIo, canvas: &mut AppState) {
        for _ in 0..1000 {
            files.take_opened(canvas);
            if !files.is_opening() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the open never finished");
    }

    fn commands(ctx: &egui::Context, run: impl FnOnce(&egui::Context)) -> Vec<String> {
        let mut input = egui::RawInput::default();
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        let mut run = Some(run);
        ctx.run_logic(&input, |c| run.take().unwrap()(c))
            .viewport_commands
            .get(&egui::ViewportId::ROOT)
            .map_or_else(Vec::new, |c| c.iter().map(|c| format!("{c:?}")).collect())
    }

    /// #1041: nothing saves, replaces or starts over the drawing that is
    /// being replaced, closing still works, and what arrives is the drawing
    /// a fresh load and a full rebuild give.
    #[test]
    fn a_drawing_on_its_way_in_leaves_the_one_on_show_alone() {
        let dir = folder("held");
        let (old, new) = (dir.join("old.lcs"), dir.join("new.lcs"));
        let old_text = written(&old, 1);
        written(&new, 3);
        let ctx = egui::Context::default();
        let mut files = FileIo::new(&ctx, None);
        let mut canvas = AppState::default();
        files.open_path(&mut canvas, old.clone());
        // A change the user chose to leave.
        add(&mut canvas, 9.0);
        assert!(files.dirty(&canvas));

        let go = held();
        files.open_path(&mut canvas, new.clone());
        assert!(files.is_opening());
        files.save_now(&canvas);
        assert_eq!(std::fs::read_to_string(&old).unwrap(), old_text);
        files.new_document(&ctx, &mut canvas);
        files.open_path(&mut canvas, old.clone());
        assert!(files.pending.is_none());
        assert_eq!(canvas.document().entities().len(), 2);
        assert_eq!(files.doc_name(), "old.lcs");
        let closing = commands(&ctx, |c| files.close_requested(c, &canvas));
        assert!(!closing.iter().any(|c| c == "CancelClose"), "{closing:?}");

        go.send(()).unwrap();
        finish(&mut files, &mut canvas);
        assert_eq!(files.doc_name(), "new.lcs");
        assert_eq!(files.recent.first(), Some(&new));
        assert!(!files.dirty(&canvas));
        assert_eq!(canvas.document().entities().len(), 3);
        let text = std::fs::read_to_string(&new).unwrap();
        assert_eq!(canvas.document(), &locus_doc::file::load(&text).unwrap());
        let (items, bounds) = (
            format!("{:?}", canvas.doc.scene.items),
            canvas.doc.scene.bounds,
        );
        canvas.rebuild();
        assert_eq!(items, format!("{:?}", canvas.doc.scene.items));
        assert_eq!(bounds, canvas.doc.scene.bounds);
        THREADED.set(false);
    }

    /// A file that fails leaves the drawing, its name and its unsaved mark.
    #[test]
    fn a_file_that_fails_changes_nothing() {
        let dir = folder("bad");
        let (old, bad) = (dir.join("old.lcs"), dir.join("bad.lcs"));
        written(&old, 1);
        std::fs::write(&bad, "not a drawing").unwrap();
        let mut files = FileIo::new(&egui::Context::default(), None);
        let mut canvas = AppState::default();
        files.open_path(&mut canvas, old.clone());
        add(&mut canvas, 9.0);
        files.recent.insert(0, bad.clone());
        let go = held();
        files.open_path(&mut canvas, bad.clone());
        go.send(()).unwrap();
        finish(&mut files, &mut canvas);
        assert_eq!(files.doc_name(), "old.lcs");
        assert_eq!(canvas.document().entities().len(), 2);
        assert!(files.dirty(&canvas));
        assert!(files.error.is_some());
        assert!(!files.recent.contains(&bad));
        THREADED.set(false);
    }

    /// The sign waits, as Export's does, and is announced (#642).
    #[test]
    fn the_sign_shows_after_a_moment_and_is_announced() {
        let dir = folder("sign");
        let new = dir.join("new.lcs");
        written(&new, 1);
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut files = FileIo::new(&ctx, None);
        let mut canvas = AppState::default();
        let go = held();
        files.open_path(&mut canvas, new);
        let mut said = |time: f64| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                time: Some(time),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| files.opening_sign(ui.ctx()))
                .cleared()
                .platform_output
                .accesskit_update
                .is_some_and(|u| {
                    u.nodes.iter().any(|(_, n)| {
                        n.value() == Some(OPENING)
                            && n.live() == Some(egui::accesskit::Live::Polite)
                    })
                })
        };
        assert!(!said(1.0));
        assert!(!said(1.1));
        assert!((0..5).any(|i| said(1.4 + 0.1 * f64::from(i))));
        go.send(()).unwrap();
        finish(&mut files, &mut canvas);
        THREADED.set(false);
    }
}
