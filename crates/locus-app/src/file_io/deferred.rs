// SPDX-License-Identifier: AGPL-3.0-or-later

//! Export formats written after the Export window closes (#827): the web
//! build's exporter plugins, which answer from a worker some time later.
//!
//! The window treats one like any other format (errors, Export anyway, machine
//! profiles). Export keeps the prepared drawing as a job, which the plugin
//! host takes, so editing while the plugin runs doesn't change the file.
//! The window stays until the plugin answers (#854).

// Only the web build has such plugins; the desktop build tests this.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::collections::BTreeSet;

use locus_export::{ExportError, ExportModel, Exported, Exporter, Registry};

/// What an exporter plugin says about its format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Format {
    pub id: String,
    pub name: String,
    pub extension: String,
    pub mime: String,
}

/// Stands in the registry for the format, so the menu, the window and the
/// machine profiles know it. It never writes: the job does.
impl Exporter for Format {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn extension(&self) -> &str {
        &self.extension
    }

    fn mime(&self) -> &str {
        &self.mime
    }

    fn export(&self, _: &ExportModel) -> Result<Exported, ExportError> {
        Err(ExportError::Failed(
            "this format is written by its plugin".to_owned(),
        ))
    }
}

#[derive(Debug, Default)]
pub(super) struct Deferred {
    ids: BTreeSet<String>,
    /// The drawing to write, until the plugin host takes it.
    waiting: Option<ExportModel>,
    /// The format being written; one at a time.
    running: Option<Format>,
    /// The Export window is waiting for the running job.
    window: bool,
    /// Cancel was pressed: drop what the running job writes.
    cancelled: bool,
}

impl Deferred {
    pub(super) fn is(&self, format: &str) -> bool {
        self.ids.contains(format)
    }

    /// The open window is the one being written.
    pub(super) fn writing_window(&self) -> bool {
        self.window
    }

    /// The job just started is the window's, which waits for it.
    pub(super) fn keep_window(&mut self) {
        self.window = self.running.is_some();
    }

    /// The window was cancelled, and with it the file it waited for.
    pub(super) fn cancel_window(&mut self) {
        self.cancelled |= std::mem::take(&mut self.window);
    }

    /// The window shows something else now; the job still finishes.
    pub(super) fn leave_window(&mut self) {
        self.window = false;
    }

    /// `format` can't start: another export is still being written.
    pub(super) fn blocks(&self, format: &str) -> bool {
        self.is(format) && self.running.is_some()
    }
}

impl super::FileIo {
    /// The built-in formats plus `formats`. Returns the ids left out because
    /// another format already has them.
    pub(crate) fn set_deferred_formats(&mut self, formats: Vec<Format>) -> Vec<String> {
        let mut registry = Registry::builtin();
        let mut ids = BTreeSet::new();
        let mut skipped = Vec::new();
        for f in formats {
            let id = f.id.clone();
            if registry.add(Box::new(f)) {
                ids.insert(id);
            } else {
                skipped.push(id);
            }
        }
        self.exporters = registry;
        // A window open on a format that went has nothing left to write.
        if self
            .export
            .as_ref()
            .is_some_and(|p| self.deferred.ids.contains(&p.format) && !ids.contains(&p.format))
        {
            self.close_window();
            self.error = Some(
                "The export plugin for this format was removed, so the Export window was closed."
                    .to_owned(),
            );
        }
        self.deferred.ids = ids;
        skipped
    }

    /// The export window, or the file at once, for a format picked elsewhere.
    pub(crate) fn export_as(
        &mut self,
        format: &str,
        canvas: &crate::state::AppState,
        settings: &crate::settings::Settings,
    ) {
        self.begin_export(format, canvas, settings);
    }

    /// Keep `model` to be written in `format`; nothing while one is running.
    pub(super) fn start_job(&mut self, format: &str, model: &ExportModel) {
        if self.deferred.running.is_some() {
            return;
        }
        let Some(e) = self.exporters.get(format) else {
            return;
        };
        self.deferred.running = Some(Format {
            id: e.id().to_owned(),
            name: e.name().to_owned(),
            extension: e.extension().to_owned(),
            mime: e.mime().to_owned(),
        });
        self.deferred.waiting = Some(model.clone());
    }

    /// The export waiting to be written: its format id and drawing.
    pub(crate) fn take_job(&mut self) -> Option<(String, ExportModel)> {
        let id = self.deferred.running.as_ref()?.id.clone();
        Some((id, self.deferred.waiting.take()?))
    }

    /// The plugin answered. Returns the file to download (name, bytes, MIME
    /// type), or shows why there is none.
    pub(crate) fn finish_job(
        &mut self,
        result: Result<Vec<u8>, String>,
    ) -> Option<(String, Vec<u8>, String)> {
        let format = self.deferred.running.take()?;
        self.deferred.waiting = None;
        let window = std::mem::take(&mut self.deferred.window);
        if std::mem::take(&mut self.deferred.cancelled) {
            return None;
        }
        // As the desktop's write: done with the window once there is a
        // file, back to it when there is none (#854).
        if window && result.is_ok() {
            self.close_window();
        } else if window {
            self.export_front = true;
        }
        match result {
            Ok(bytes) => {
                let stem = self.name.as_deref().map_or("untitled", super::strip_ext);
                self.done = Some(format!(
                    "Exported {}: the browser is downloading the file",
                    format.id.to_uppercase()
                ));
                Some((format!("{stem}.{}", format.extension), bytes, format.mime))
            }
            Err(e) => {
                self.error = Some(format!("Export failed: {e}."));
                None
            }
        }
    }
}
