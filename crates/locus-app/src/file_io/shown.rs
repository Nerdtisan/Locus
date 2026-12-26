// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the Export window shows of a prepared export, kept with it (#837).

use std::cell::OnceCell;
use std::ops::Deref;
use std::sync::Arc;

use locus_doc::Document;
use locus_export::prepare::Prepared;
use locus_export::{GradientsAs, LeaveOut, MachineProfile};

use super::{ExtraChecks, ExtraFinding};
use crate::views::canvas::{MachinePath, Preview, machine_paths, preview_of};

#[cfg(test)]
thread_local! {
    /// How many times the preview's paths were made on this thread.
    pub(super) static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The gradient option a format takes: SVG, PDF and PNG take the user's
/// (#649); the rest write gradients as they always did.
pub(super) fn gradients_for(format: &str, gradients: GradientsAs) -> GradientsAs {
    if matches!(format, "svg" | "pdf" | "png") {
        gradients
    } else {
        GradientsAs::Gradient
    }
}

/// Which lines the box takes out of a file in `format` (SPEC §8): in a
/// picture with no machine, only what can go without the picture changing; in
/// everything a machine draws, all that is inside the covering shape.
pub(super) fn leave_out_for(
    format: &str,
    profile: Option<&MachineProfile>,
    ticked: bool,
) -> LeaveOut {
    let picture = !profile.is_some_and(|p| p.is_machine());
    match format {
        _ if !ticked => LeaveOut::Nothing,
        "svg" | "pdf" if picture => LeaveOut::Hidden,
        "png" if picture => LeaveOut::HiddenInPixels,
        _ => LeaveOut::AtTheEdge,
    }
}

/// Is a model prepared for `window` with these choices the one Machine
/// preview, on `preview`, would prepare? The preview never has auto-fixes or
/// gradients as lines.
pub(super) fn draws_as_preview(
    fix: bool,
    gradients: GradientsAs,
    leave_out: LeaveOut,
    window: Option<&MachineProfile>,
    preview: Option<&MachineProfile>,
) -> bool {
    let told = |p: Option<&MachineProfile>| p.filter(|p| !p.prepares_as_none()).cloned();
    !fix
        && gradients == GradientsAs::Gradient
        // Machine preview always stops at the edge.
        && !matches!(leave_out, LeaveOut::Hidden | LeaveOut::HiddenInPixels)
        && told(window) == told(preview)
}

/// Everything a prepared export is made from. The document is a copy, so
/// any edit, undo, AI change or other file shows as a difference; no
/// revision counter has to be kept in step. The one copy is shared by the
/// worker that prepares it and the result it comes back with.
#[derive(Debug, Clone)]
pub(super) struct Inputs {
    pub(super) doc: Arc<Document>,
    pub(super) fix: bool,
    pub(super) profile: Option<MachineProfile>,
    /// What the format makes of the gradient option. Preparing sees nothing
    /// else of the format, so one result serves SVG, PDF and PNG.
    pub(super) gradients: GradientsAs,
    /// **Leave out covered lines** (#877).
    pub(super) leave_out: LeaveOut,
    /// Make Machine preview's paths too, for its profile: it is waiting for
    /// them. Only where the model above is the one it would prepare.
    pub(super) preview: Option<Box<Option<MachineProfile>>>,
    /// The validator plugins' checks; reloaded ones are others.
    pub(super) checks: Option<ExtraChecks>,
}

impl Inputs {
    /// Would preparing from these options make the same as preparing with
    /// what is chosen now? The drawing is compared apart.
    pub(super) fn same_options(
        &self,
        fix: bool,
        profile: Option<&MachineProfile>,
        gradients: GradientsAs,
        leave_out: LeaveOut,
        checks: Option<&ExtraChecks>,
    ) -> bool {
        let same_checks = match (&self.checks, checks) {
            (Some(a), Some(b)) => Arc::ptr_eq(&a.0, &b.0),
            (None, None) => true,
            _ => false,
        };
        self.fix == fix
            && self.gradients == gradients
            && self.leave_out == leave_out
            && self.profile.as_ref() == profile
            && same_checks
    }

    /// Prepare, check and, where there is a bed to show them on, make the
    /// preview's paths. Runs on the worker.
    pub(super) fn make(self) -> Shown {
        #[cfg(test)]
        super::PREPARED.set(super::PREPARED.get() + 1);
        let prepared = locus_export::prepare_export(
            &self.doc,
            self.fix,
            self.profile.as_ref(),
            self.gradients,
            self.leave_out,
        );
        let extra = self
            .checks
            .as_ref()
            .map(|c| (c.0)(&prepared.model))
            .unwrap_or_default();
        let bed = self.profile.as_ref().is_some_and(|p| p.bed.is_some());
        let preview = self
            .preview
            .as_ref()
            .map(|p| Box::new(preview_of(&self.doc, &prepared, p.as_ref().as_ref())));
        let shown = Shown {
            preview,
            prepared: Arc::new(prepared),
            extra,
            paths: OnceCell::new(),
            from: Some(self),
        };
        if bed {
            shown.paths();
        }
        shown
    }
}

/// A prepared export, the validator plugins' findings on it (#234) and the
/// placement preview's paths.
///
/// The paths depend on the model alone (the bed, the placement and the view
/// are applied as they are drawn), and there is no `DerefMut`: the model
/// can only change by replacing all of this, which drops the paths.
#[derive(Debug, Clone)]
pub(super) struct Shown {
    /// Shared with the worker that writes it, so it is never copied.
    prepared: Arc<Prepared>,
    pub(super) extra: Vec<ExtraFinding>,
    paths: OnceCell<Arc<Vec<MachinePath>>>,
    /// Machine preview's, when it asked.
    pub(super) preview: Option<Box<Preview>>,
    /// `None` for a model that is not simply what these would make.
    pub(super) from: Option<Inputs>,
}

impl Shown {
    pub(super) fn prepared(&self) -> Arc<Prepared> {
        self.prepared.clone()
    }

    pub(super) fn paths(&self) -> &Arc<Vec<MachinePath>> {
        self.paths.get_or_init(|| {
            #[cfg(test)]
            BUILT.set(BUILT.get() + 1);
            Arc::new(machine_paths(&self.prepared.model))
        })
    }
}

impl Deref for Shown {
    type Target = Prepared;

    fn deref(&self) -> &Prepared {
        &self.prepared
    }
}

/// For tests that fake a finding; it drops what a replacement would.
#[cfg(test)]
impl std::ops::DerefMut for Shown {
    fn deref_mut(&mut self) -> &mut Prepared {
        self.paths = OnceCell::new();
        Arc::make_mut(&mut self.prepared)
    }
}
