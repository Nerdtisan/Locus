// SPDX-License-Identifier: AGPL-3.0-or-later
//! Plugins in the desktop app (SPEC §15; #182, #183, #184).
//!
//! - **Install** a `.locusplugin` into the app's plugin folder; the host
//!   checks the archive, manifest and component first (§15.7).
//! - **Plugin manager** (#235): each installed plugin with its version,
//!   kinds, author, licence, Unsigned label (until signing lands, §15.4) and
//!   granted capabilities (none in v1, said plainly); enable/disable without
//!   uninstalling, the README as plain text, uninstall with confirmation. A
//!   disabled plugin is never loaded: its objects show "plugin missing".
//! - **Generators**: the parameter panel is drawn from the plugin's schema
//!   (§15.3). Inserting or editing is one command, so one undo step (§11). A
//!   failed call shows its error and changes nothing.
//! - **Modifiers** (§15.2): applied to the selected chain as a
//!   non-destructive object; the sketch re-runs the installed plugin when
//!   the chain changes ([`RegistryRunner`]).
//! - **Exporters** (§15.2): listed in File ▸ Export beside the built-ins,
//!   never replacing one.
//! - **Importers** (§15.2, #233): Plugins ▸ Import with …; the app picks and
//!   reads the file, and the geometry lands on a new locked Reference layer
//!   as one undo step.
//! - **Validators** (§15.2, §8, #234): their findings join the built-in
//!   checks in the pre-export panel. One that fails adds a warning; it can't
//!   hide or stop the built-in checks.
//! - **Plugin objects**: edit their parameters, or update them to the
//!   installed plugin version, explicitly; a generator never re-runs on its
//!   own (§15.5). Without the plugin they keep working from their cached
//!   geometry, with a "plugin missing" badge (modifiers: "out of date" once
//!   their source changes).
//!
//! Desktop-only (SPEC §0). Every call runs under the host's limits (a CPU
//! budget, 256 MB, 5 s). **Insert / Apply / Update** run on a background
//! thread (#214): the panel shows "Running…" with a Cancel button, and the
//! result is applied as one command when it arrives. Cancel stops the call
//! at the host's next epoch tick and drops the result, so nothing changes.
//!
//! A modifier that re-runs because its source was edited stays on the UI
//! thread, inside that edit's command ([`RegistryRunner`]): the re-run output
//! is part of the same undo step as the edit (§11), and running it later
//! would split one user action into two steps or apply output computed from
//! a source that has since changed again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use egui::{RichText, Ui};
use std::sync::Arc;

use locus_doc::generated::{GenPath, PluginRef, modifier_input};
use locus_doc::{EntityId, LayerId};
use locus_geom::Vec2;
use locus_plugin_host::archive::MAX_ARCHIVE_BYTES;
use locus_plugin_host::doc::{from_stored, import_command, resolve, skipped_by_import, to_paths};
use locus_plugin_host::export::PluginExporter;
use locus_plugin_host::registry::{Installed, Registry};
use locus_plugin_host::runner::RegistryRunner;
use locus_plugin_host::types::{Kind, Param, Severity};
use locus_plugin_host::validate::MAX_IMPORT_BYTES;
use locus_plugin_host::validators;
use locus_plugin_host::{Host, Plugin};

use crate::actions::{self, plugin_actions};
use crate::file_io::{ExtraChecks, ExtraFinding, FileIo};
use crate::plugin_job::{Job, Poll};
use crate::plugin_ui::{
    Done, Panel, PanelAction, Placement, Target, command, doc_parameters, show_panel,
};
use crate::state::AppState;

/// The app's plugin folder, next to its settings.
pub(crate) fn plugin_dir() -> Option<PathBuf> {
    crate::data_dir::dir().map(|d| d.join("plugins"))
}

fn read_limited(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut data))
        .map_err(|e| format!("couldn't read the file ({})", e.kind()))?;
    if data.len() > limit {
        return Err("the file is too large".into());
    }
    Ok(data)
}

#[derive(Debug, Default)]
pub struct Plugins {
    host: Option<Host>,
    installed: Vec<Installed>,
    listed: bool,
    /// Loaded components by plugin id; dropped on install and uninstall.
    loaded: BTreeMap<String, Plugin>,
    panel: Option<Panel>,
    manage: bool,
    /// The user just asked for it: bring it to the front (#712).
    manage_front: bool,
    /// Plugin id awaiting "really uninstall?".
    confirm: Option<String>,
    message: Option<String>,
    runner: Option<Arc<RegistryRunner>>,
    /// The installed set changed: rebuild the export formats and checks.
    exporters_dirty: bool,
    /// Importer plugin id chosen in the menu, run on the next frame.
    pending_import: Option<String>,
    /// The README being shown: plugin name and its text.
    readme: Option<(String, String)>,
    /// The user just asked for it: bring it to the front (#712).
    readme_front: bool,
    /// "Install plugin…" was clicked in the manager; opens the file dialog
    /// after the frame.
    pending_install: bool,
    /// The plugin call running in the background, if any (#214).
    running: Option<Running>,
}

/// A plugin call in flight and what's needed to turn its result into a
/// command when it arrives.
#[derive(Debug)]
struct Running {
    id: String,
    target: Target,
    /// A new modifier object's source curves.
    sources: Vec<EntityId>,
    /// Where a new generator object goes, as it was when the call started.
    layer: LayerId,
    origin: Vec2,
    job: Job<Result<Done, String>>,
}

/// The plugin call itself, on the background thread. Everything it needs is
/// owned, so it never touches the document (§15.3).
fn call(plugin: &Plugin, values: &[Param], input: Option<Vec<GenPath>>) -> Result<Done, String> {
    let info = plugin.info();
    let err = |e: locus_plugin_host::CallError| e.to_string();
    match input {
        Some(input) => {
            let schema = plugin.modifier_schema().map_err(err)?;
            let params = resolve(&schema, values).map_err(|e| e.to_string())?;
            let out = plugin.modify(&to_paths(&input), &params).map_err(err)?;
            Ok(Done::modified(info, &params, &input, &out))
        }
        None => {
            let schema = plugin.generator_schema().map_err(err)?;
            let params = resolve(&schema, values).map_err(|e| e.to_string())?;
            let generated = plugin.generate(&params).map_err(err)?;
            Ok(Done::generated(info, &params, &generated))
        }
    }
}

impl Plugins {
    #[cfg(test)]
    pub(crate) fn say_for_test(&mut self) {
        self.message = Some("The plugin said something.".to_owned());
    }

    #[cfg(test)]
    pub(crate) fn readme_for_test(&mut self) {
        self.readme = Some(("Example".to_owned(), "What it does.".to_owned()));
        self.readme_front = true;
    }

    fn registry() -> Result<Registry, String> {
        plugin_dir()
            .map(Registry::new)
            .ok_or_else(|| "this system has no folder for plugins".to_owned())
    }

    fn host(&mut self) -> Result<&Host, String> {
        if self.host.is_none() {
            self.host = Some(Host::new().map_err(|e| e.to_string())?);
        }
        self.host
            .as_ref()
            .ok_or_else(|| "the plugin host didn't start".to_owned())
    }

    fn refresh(&mut self) {
        self.installed = Self::registry().map(|r| r.list()).unwrap_or_default();
        self.listed = true;
    }

    /// Connects the plugins to the sketch (modifier re-runs) and to File ▸
    /// Export (exporter plugins). Called once at start-up.
    pub fn attach(&mut self, canvas: &mut AppState, files: &mut FileIo) {
        if let Ok(reg) = Self::registry() {
            let runner = Arc::new(RegistryRunner::new(reg));
            canvas.set_plugin_runner(Some(runner.clone()));
            self.runner = Some(runner);
        }
        self.refresh();
        self.update_exporters(files);
    }

    /// The built-in formats plus every installed exporter plugin that loads.
    /// A plugin can't take a built-in's id (`Registry::add`).
    fn update_exporters(&mut self, files: &mut FileIo) {
        let mut formats = locus_export::Registry::builtin();
        let ids: Vec<String> = self
            .installed
            .iter()
            .filter(|i| i.enabled && i.manifest.kinds.contains(&Kind::Exporter))
            .map(|i| i.manifest.id.clone())
            .collect();
        let mut skipped = Vec::new();
        for id in ids {
            let loaded = Self::registry().and_then(|reg| {
                let host = self.host()?;
                let (_, p) = reg.load(host, &id).map_err(|e| e.to_string())?;
                PluginExporter::new(p).map_err(|e| e.to_string())
            });
            match loaded {
                Ok(e) => {
                    if !formats.add(Box::new(e)) {
                        skipped.push(id);
                    }
                }
                Err(_) => skipped.push(id),
            }
        }
        if !skipped.is_empty() {
            self.message = Some(format!(
                "Some exporter plugins couldn't be added to File ▸ Export \
                 (they failed to load or use a format id that's taken): {}",
                skipped.join(", ")
            ));
        }
        files.set_exporters(formats);
        self.update_validators(files);
        self.exporters_dirty = false;
    }

    /// Every installed validator plugin that loads becomes an extra
    /// pre-export check (#234).
    fn update_validators(&mut self, files: &mut FileIo) {
        let ids: Vec<String> = self
            .installed
            .iter()
            .filter(|i| i.enabled && i.manifest.kinds.contains(&Kind::Validator))
            .map(|i| i.manifest.id.clone())
            .collect();
        let mut plugins = Vec::new();
        let mut skipped = Vec::new();
        for id in ids {
            let loaded = Self::registry().and_then(|reg| {
                let host = self.host()?;
                reg.load(host, &id)
                    .map(|(_, p)| p)
                    .map_err(|e| e.to_string())
            });
            match loaded {
                Ok(p) => plugins.push(p),
                Err(_) => skipped.push(id),
            }
        }
        if !skipped.is_empty() {
            self.message = Some(format!(
                "Some validator plugins couldn't be loaded: {}",
                skipped.join(", ")
            ));
        }
        if plugins.is_empty() {
            files.set_checks(None);
            return;
        }
        let check = move |model: &locus_export::ExportModel| {
            let refs: Vec<&Plugin> = plugins.iter().collect();
            validators::run(&refs, model)
                .into_iter()
                .map(|f| ExtraFinding {
                    error: f.severity == Severity::Error,
                    message: format!("{}: {}", f.plugin, f.message),
                    entities: f.entities,
                })
                .collect()
        };
        files.set_checks(Some(ExtraChecks(Arc::new(check))));
    }

    /// After an install or uninstall: reload plugins everywhere.
    fn changed(&mut self) {
        self.loaded.clear();
        if let Some(r) = &self.runner {
            r.reload();
        }
        self.refresh();
        self.exporters_dirty = true;
    }

    fn installed(&mut self, id: &str) -> Option<&Installed> {
        if !self.listed {
            self.refresh();
        }
        self.installed.iter().find(|i| i.manifest.id == id)
    }

    fn plugin(&mut self, id: &str) -> Result<&Plugin, String> {
        if !self.loaded.contains_key(id) {
            let reg = Self::registry()?;
            let host = self.host()?;
            let (_, p) = reg.load(host, id).map_err(|e| e.to_string())?;
            self.loaded.insert(id.to_owned(), p);
        }
        self.loaded
            .get(id)
            .ok_or_else(|| "the plugin isn't loaded".to_owned())
    }

    // ── Menu ────────────────────────────────────────────────────────────────

    /// The plugin commands that become registry actions (design §6.13):
    /// enabled generators and modifiers, in install order.
    pub fn plugin_actions(&self) -> Vec<actions::PluginAction> {
        plugin_actions(
            self.installed
                .iter()
                .filter(|i| i.enabled)
                .map(|i| &i.manifest),
        )
    }

    pub fn menu(&mut self, ui: &mut Ui, reg: &mut actions::Registry, canvas: &AppState) {
        if !self.listed {
            self.refresh();
        }
        reg.sync_plugins(self.plugin_actions());
        if ui.button("Install plugin…").clicked() {
            ui.close();
            self.open_install();
        }
        if ui.button("Plugin manager…").clicked() {
            ui.close();
            self.open_manager();
        }
        ui.separator();
        if reg
            .plugin_actions(actions::PluginKind::Generator)
            .next()
            .is_none()
        {
            ui.weak("No generator plugins installed.");
        }
        self.action_buttons(ui, reg, actions::PluginKind::Generator, canvas);
        let importers: Vec<(String, String)> = self
            .installed
            .iter()
            .filter(|i| i.enabled && i.manifest.kinds.contains(&Kind::Importer))
            .map(|i| (i.manifest.id.clone(), i.manifest.name.clone()))
            .collect();
        if !importers.is_empty() {
            ui.separator();
            for (id, name) in importers {
                if ui
                    .button(format!("Import with {name}…"))
                    .on_hover_text("Adds the file as reference geometry on a new locked layer.")
                    .clicked()
                {
                    ui.close();
                    self.pending_import = Some(id);
                }
            }
        }
        if reg
            .plugin_actions(actions::PluginKind::Modifier)
            .next()
            .is_some()
        {
            ui.separator();
            self.action_buttons(ui, reg, actions::PluginKind::Modifier, canvas);
        }
    }

    /// One button per plugin action of `kind`, drawn from the registry.
    fn action_buttons(
        &mut self,
        ui: &mut Ui,
        reg: &actions::Registry,
        kind: actions::PluginKind,
        canvas: &AppState,
    ) {
        for a in reg.plugin_actions(kind) {
            let on = reg.enabled(a, canvas);
            let mut r = ui.add_enabled(on.yes(), egui::Button::new(a.label.as_ref()));
            if let actions::Enabled::No(why) = &on {
                r = r.on_disabled_hover_text(why.as_ref());
            }
            if r.clicked()
                && let actions::Op::Plugin { plugin, kind } = &a.op
            {
                ui.close();
                actions::PluginHost::run_action(self, plugin, *kind, canvas);
            }
        }
    }

    /// UTILITIES ▸ Install plugin… (#325).
    pub fn open_install(&mut self) {
        self.install();
    }

    /// UTILITIES ▸ Manage plugins… and OUTPUT ▸ Exporter plugins… (#325).
    pub fn open_manager(&mut self) {
        self.refresh();
        self.manage = true;
        self.manage_front = true;
    }

    fn install(&mut self) {
        let Some(path) = crate::owner::file_dialog()
            .add_filter("Locus plugin", &["locusplugin"])
            .pick_file()
        else {
            return;
        };
        let result = read_limited(&path, MAX_ARCHIVE_BYTES).and_then(|bytes| {
            let reg = Self::registry()?;
            let host = self.host()?;
            reg.install(host, &bytes).map_err(|e| e.to_string())
        });
        self.message = Some(match result {
            Ok(i) => {
                format!(
                    "Installed {} {} ({}).",
                    i.manifest.name,
                    i.manifest.version,
                    i.trust_label().to_lowercase()
                )
            }
            Err(e) => format!("Couldn't install the plugin: {e}"),
        });
        self.changed();
    }

    /// Asks for a file the importer accepts, reads it (the plugin gets bytes,
    /// never a path, §15.4) and adds its geometry as one undo step. Any
    /// failure is shown and changes nothing.
    fn import(&mut self, canvas: &mut AppState, id: &str) {
        let exts = match self.plugin(id).and_then(|p| {
            let exts = p.import_extensions().map_err(|e| e.to_string())?;
            Ok((p.info().name.clone(), exts))
        }) {
            Ok(x) => x,
            Err(e) => {
                self.message = Some(format!("Couldn't use the importer: {e}"));
                return;
            }
        };
        let (name, exts) = exts;
        let Some(path) = crate::owner::file_dialog()
            .add_filter(&name, &exts)
            .pick_file()
        else {
            return;
        };
        // The layer is named after the file (no directory), like a document title.
        let layer: String = path
            .file_name()
            .map(|n| n.to_string_lossy().chars().take(128).collect())
            .unwrap_or_else(|| "Imported".to_owned());
        let result = read_limited(&path, MAX_IMPORT_BYTES)
            .and_then(|bytes| self.plugin(id)?.import(&bytes).map_err(|e| e.to_string()))
            .and_then(|paths| {
                let cmd =
                    import_command(canvas.document(), &layer, &paths).map_err(|e| e.to_string())?;
                canvas.apply(&cmd).map_err(|e| e.to_string())?;
                Ok(skipped_by_import(&paths))
            });
        match result {
            Ok(0) => {}
            Ok(n) => {
                self.message = Some(format!(
                    "Imported, but skipped {n} shape(s) that can't be drawn"
                ));
            }
            Err(e) => self.message = Some(format!("Couldn't import the file: {e}")),
        }
    }

    // ── Parameter panel ─────────────────────────────────────────────────────

    /// Opens the panel for a plugin; `stored` pre-fills an existing object's
    /// values (ones the current schema no longer has are dropped).
    fn open(&mut self, id: &str, target: Target, stored: Option<&PluginRef>) {
        let modifier = target.modifier();
        let opened = self.plugin(id).and_then(|p| {
            let schema = if modifier {
                p.modifier_schema()
            } else {
                p.generator_schema()
            }
            .map_err(|e| e.to_string())?;
            Ok((p.info().name.clone(), schema))
        });
        match opened {
            Ok((name, schema)) => {
                let values = match stored {
                    Some(r) => from_stored(&schema, &r.params),
                    None => locus_plugin_host::doc::defaults(&schema),
                }
                .into_iter()
                .map(|p| p.value)
                .collect();
                self.panel = Some(Panel {
                    id: id.to_owned(),
                    name,
                    schema,
                    values,
                    target,
                    error: None,
                    front: true,
                });
            }
            Err(e) => self.message = Some(format!("Couldn't open the plugin: {e}")),
        }
    }

    /// Starts the plugin call on a background thread (#214). What the call
    /// needs from the document (a modifier's input, where to insert) is read
    /// now; the result becomes one command in [`Self::finish`]. `Err` means
    /// nothing started and nothing changed.
    fn start(
        &mut self,
        canvas: &AppState,
        id: &str,
        values: Vec<Param>,
        target: Target,
    ) -> Result<(), String> {
        if self.running.is_some() {
            return Err("another plugin call is still running".into());
        }
        let plugin = self.plugin(id)?.clone();
        let doc = canvas.document();
        let (sources, input) = if target.modifier() {
            let sources = match &target {
                Target::Modify(curves) => curves.clone(),
                Target::EditModifier(rid) => doc
                    .recipe(*rid)
                    .map(|r| r.sources.clone())
                    .ok_or("the modifier object is gone")?,
                _ => Vec::new(),
            };
            let input = modifier_input(doc, &sources).map_err(|e| e.to_string())?;
            (sources, Some(input))
        } else {
            (Vec::new(), None)
        };
        let (layer, origin) = (canvas.current_layer(), canvas.insert_point());
        let job = Job::spawn(move |token| call(&plugin.with_cancel(token), &values, input))?;
        self.running = Some(Running {
            id: id.to_owned(),
            target,
            sources,
            layer,
            origin,
            job,
        });
        Ok(())
    }

    /// Applies a finished call as one command (one undo step); `Err` changes
    /// nothing. The document may have changed while the call ran: an object
    /// that's gone makes the command fail cleanly.
    fn finish(canvas: &mut AppState, r: Running, done: Done) -> Result<(), String> {
        let place = Placement {
            target: r.target,
            sources: r.sources,
            layer: r.layer,
            origin: r.origin,
        };
        let cmd = command(place, done)?;
        canvas.apply(&cmd).map_err(|e| e.to_string())
    }

    /// Checks the running call once a frame and applies its result.
    fn poll_running(&mut self, ctx: &egui::Context, canvas: &mut AppState) {
        let Some(r) = &self.running else {
            return;
        };
        let outcome = match r.job.poll() {
            Poll::Running => {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
                return;
            }
            Poll::Done(result) => result,
            Poll::Lost => Err("the plugin call stopped unexpectedly".into()),
        };
        let Some(r) = self.running.take() else {
            return;
        };
        let from_panel = self.panel.as_ref().is_some_and(|p| p.id == r.id);
        match outcome.and_then(|done| Self::finish(canvas, r, done)) {
            Ok(()) if from_panel => self.panel = None,
            Ok(()) => {}
            Err(e) if from_panel => {
                if let Some(p) = self.panel.as_mut() {
                    p.error = Some(e);
                }
            }
            Err(e) => self.message = Some(format!("The plugin call failed: {e}")),
        }
    }

    /// Stops the running call; its result is dropped, so nothing changes.
    fn cancel_running(&mut self) {
        if let Some(r) = self.running.take() {
            r.job.cancel();
        }
    }

    pub fn windows(&mut self, ctx: &egui::Context, canvas: &mut AppState, files: &mut FileIo) {
        if self.exporters_dirty {
            self.update_exporters(files);
        }
        if let Some(id) = self.pending_import.take() {
            self.import(canvas, &id);
        }
        if std::mem::take(&mut self.pending_install) {
            self.install();
        }
        self.poll_running(ctx, canvas);
        self.readme_window(ctx);
        self.panel_window(ctx, canvas);
        self.manage_window(ctx);
        if let Some(msg) = self.message.clone() {
            crate::dialog::Dialog::new("Plugins")
                .short()
                .show(ctx, |ui| {
                    crate::dialog::message(ui, msg);
                    let kind = crate::dialog::Confirm::Primary;
                    if crate::dialog::footer(ui, "OK", "", kind, Ok(())).is_some() {
                        self.message = None;
                    }
                });
        }
    }

    fn panel_window(&mut self, ctx: &egui::Context, canvas: &mut AppState) {
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        let running = self.running.as_ref().map(|r| r.job.elapsed());
        match show_panel(ctx, panel, &doc_parameters(canvas), running) {
            PanelAction::None => {}
            PanelAction::Close => self.panel = None,
            PanelAction::Stop => {
                self.cancel_running();
                if let Some(p) = self.panel.as_mut() {
                    p.error = Some("Cancelled. Nothing was changed.".into());
                }
            }
            PanelAction::Apply(values) => {
                let (id, target) = (panel.id.clone(), panel.target.clone());
                panel.error = None;
                if let Err(e) = self.start(canvas, &id, values, target)
                    && let Some(p) = self.panel.as_mut()
                {
                    p.error = Some(e);
                }
            }
        }
    }

    fn manage_window(&mut self, ctx: &egui::Context) {
        if !self.manage {
            return;
        }
        let mut open = true;
        let mut esc = false;
        let mut uninstall = None;
        let mut toggle: Option<(String, bool)> = None;
        let mut readme: Option<String> = None;
        crate::dialog::Dialog::new("Plugin manager")
            .front(std::mem::take(&mut self.manage_front))
            .default_size([680.0, 480.0])
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .show(ctx, |ui| {
                esc = crate::dialog::closes(ui);
                if ui.button("Install plugin…").clicked() {
                    self.pending_install = true;
                }
                ui.separator();
                if self.installed.is_empty() {
                    ui.weak("No plugins installed.");
                }
                egui::ScrollArea::vertical()
                    .max_height(420.0)
                    .show(ui, |ui| {
                        crate::theme::follow_focus_in(ui, |ui| {
                            for i in &self.installed {
                                let m = &i.manifest;
                                ui.group(|ui| {
                                    ui.horizontal(|ui| {
                                        let mut on = i.enabled;
                                        if crate::theme::checkbox(ui, &mut on, "Enabled")
                                            .on_hover_text(
                                                "A disabled plugin stays installed; \
                                             documents that use it open from their saved \
                                             geometry.",
                                            )
                                            .changed()
                                        {
                                            toggle = Some((m.id.clone(), on));
                                        }
                                        ui.label(RichText::new(&m.name).strong());
                                        ui.label(&m.version);
                                        ui.colored_label(
                                            ui.visuals().warn_fg_color,
                                            i.trust_label(),
                                        )
                                        .on_hover_text(
                                            "Plugin signing isn't available yet, so every \
                                             plugin is unsigned.",
                                        );
                                        if !i.enabled {
                                            ui.weak("(disabled)");
                                        }
                                    });
                                    egui::Grid::new(("plugin-details", &m.id))
                                        .num_columns(2)
                                        .show(ui, |ui| {
                                            let kinds: Vec<&str> =
                                                m.kinds.iter().map(|k| k.name()).collect();
                                            let kinds = kinds.join(", ");
                                            for (k, v) in [
                                                ("Id", m.id.as_str()),
                                                ("Kinds", kinds.as_str()),
                                                ("Author", m.author.as_str()),
                                                ("Licence", m.licence.as_str()),
                                            ] {
                                                ui.weak(k);
                                                ui.label(v);
                                                ui.end_row();
                                            }
                                            ui.weak("Capabilities");
                                            if i.capabilities().is_empty() {
                                                ui.label(
                                                "None: no files, network, clock or system access",
                                            )
                                            .on_hover_text(
                                                "Locus grants plugins no capabilities. Locus \
                                                     does every file dialog, read and write \
                                                     itself (SPEC §15.4).",
                                            );
                                            } else {
                                                ui.label(i.capabilities().join(", "));
                                            }
                                            ui.end_row();
                                        });
                                    if !m.description.is_empty() {
                                        ui.label(&m.description);
                                    }
                                    ui.horizontal(|ui| {
                                        if ui.button("README…").clicked() {
                                            readme = Some(m.id.clone());
                                        }
                                        if self.confirm.as_deref() == Some(m.id.as_str()) {
                                            if ui.button("Really uninstall").clicked() {
                                                uninstall = Some(m.id.clone());
                                            }
                                            if ui.button("Keep").clicked() {
                                                self.confirm = None;
                                            }
                                        } else if ui.button("Uninstall…").clicked() {
                                            self.confirm = Some(m.id.clone());
                                        }
                                    });
                                });
                            }
                        })
                    });
                ui.weak(
                    "Plugins run sandboxed, with a time and memory limit on every call. \
                     Documents keep plugin output when a plugin is disabled or removed.",
                );
            });
        if let Some(id) = readme {
            let name = self
                .installed
                .iter()
                .find(|i| i.manifest.id == id)
                .map_or_else(|| id.clone(), |i| i.manifest.name.clone());
            let text = Self::registry()
                .ok()
                .and_then(|r| r.readme(&id))
                .unwrap_or_else(|| "This plugin has no README.".to_owned());
            self.readme = Some((name, text));
            self.readme_front = true;
        }
        if let Some((id, on)) = toggle {
            self.loaded.remove(&id);
            if let Err(e) =
                Self::registry().and_then(|r| r.set_enabled(&id, on).map_err(|e| e.to_string()))
            {
                self.message = Some(format!("Couldn't change the plugin: {e}"));
            }
            self.changed();
        }
        if let Some(id) = uninstall {
            self.confirm = None;
            self.loaded.remove(&id);
            if let Err(e) =
                Self::registry().and_then(|r| r.uninstall(&id).map_err(|e| e.to_string()))
            {
                self.message = Some(format!("Couldn't uninstall: {e}"));
            }
            self.changed();
        }
        if !open || esc {
            self.manage = false;
            self.confirm = None;
        }
    }

    /// A plugin's README, as plain text: never rendered as markup or links,
    /// since it comes from the plugin's author.
    fn readme_window(&mut self, ctx: &egui::Context) {
        let Some((name, text)) = &self.readme else {
            return;
        };
        let mut open = true;
        let mut esc = false;
        crate::dialog::Dialog::new(format!("{name}: README"))
            .front(std::mem::take(&mut self.readme_front))
            .open(&mut open)
            .resizable(true)
            .default_size([560.0, 480.0])
            .show(ctx, |ui| {
                esc = crate::dialog::closes(ui);
                egui::ScrollArea::vertical()
                    .max_height(440.0)
                    .show(ui, |ui| {
                        crate::theme::follow_focus_in(ui, |ui| ui.label(text.as_str()))
                    });
                // Something for the keyboard to be on (#847): the text
                // alone takes none.
                ui.separator();
                esc |= ui.button("Close").clicked();
            });
        if !open || esc {
            self.readme = None;
        }
    }

    // ── Properties ──────────────────────────────────────────────────────────

    /// The selected plugin object's section of the Properties panel.
    pub fn properties_ui(&mut self, ui: &mut Ui, canvas: &mut AppState) {
        let Some((rid, pref, modifier)) = canvas.selected_plugin_object() else {
            return;
        };
        let kind = if modifier {
            Kind::Modifier
        } else {
            Kind::Generator
        };
        ui.label(
            RichText::new(if modifier {
                "Modifier"
            } else {
                "Plugin object"
            })
            .strong(),
        );
        let installed = self.installed(&pref.id).map(|i| {
            (
                i.manifest.version.clone(),
                i.enabled && i.manifest.kinds.contains(&kind),
            )
        });
        let (edit, update) = if modifier {
            (Target::EditModifier(rid), Target::EditModifier(rid))
        } else {
            (Target::Edit(rid), Target::Edit(rid))
        };
        match installed {
            None | Some((_, false)) => {
                ui.colored_label(ui.visuals().warn_fg_color, "⚠ Plugin missing")
                    .on_hover_text(
                        "Shown and exported from its saved geometry. Install or enable \
                         the plugin to change its parameters.",
                    );
            }
            Some((version, true)) => {
                ui.horizontal(|ui| {
                    if ui.button("Edit parameters…").clicked() {
                        self.open(&pref.id, edit, Some(&pref));
                    }
                    if version != pref.version
                        && ui
                            .button(format!("Update to {version}"))
                            .on_hover_text(
                                "Run the installed version with the same parameters. \
                                 One undo step.",
                            )
                            .clicked()
                    {
                        let values = self
                            .plugin(&pref.id)
                            .and_then(|p| {
                                if modifier {
                                    p.modifier_schema()
                                } else {
                                    p.generator_schema()
                                }
                                .map_err(|e| e.to_string())
                            })
                            .map(|schema| from_stored(&schema, &pref.params));
                        let result = values.and_then(|v| self.start(canvas, &pref.id, v, update));
                        if let Err(e) = result {
                            self.message = Some(format!("Couldn't update the object: {e}"));
                        }
                    }
                });
            }
        }
        if modifier && canvas.plugin_object_stale(rid) {
            ui.colored_label(ui.visuals().warn_fg_color, "⚠ Out of date")
                .on_hover_text(
                    "Its source changed and the plugin couldn't run again (missing, a \
                     different version, or it failed). The saved output is shown.",
                );
        }
        canvas.plugin_object_ui(ui, &pref);
        if !modifier {
            ui.weak("Drag or constrain its two frame points to place and turn it.");
        }
        if ui
            .button("Explode")
            .on_hover_text(
                "Turn it into ordinary, editable geometry, keeping the plugin's \
                 constraints where they still fit. One undo step.",
            )
            .clicked()
        {
            match canvas.explode_plugin_object(rid) {
                Ok(0) => {}
                Ok(n) => {
                    self.message = Some(format!(
                        "Exploded. {n} of the plugin's constraints were left out: they \
                         would have turned the object back to the axes, or conflicted \
                         with or repeated other constraints."
                    ));
                }
                Err(e) => self.message = Some(format!("Couldn't explode it: {e}")),
            }
        }
        ui.separator();
    }
}

impl actions::PluginHost for Plugins {
    fn run_action(&mut self, plugin: &str, kind: actions::PluginKind, canvas: &AppState) {
        match kind {
            actions::PluginKind::Generator => self.open(plugin, Target::Insert, None),
            actions::PluginKind::Modifier => {
                self.open(plugin, Target::Modify(canvas.selected_curves()), None);
            }
        }
    }
}
