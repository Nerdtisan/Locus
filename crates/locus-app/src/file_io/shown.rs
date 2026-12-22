// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the Export window shows of a prepared export, kept with it (#837).

use std::cell::OnceCell;
use std::ops::Deref;

use locus_doc::Document;
use locus_export::prepare::Prepared;
use locus_export::{GradientsAs, MachineProfile};

use crate::views::canvas::{MachinePath, machine_paths};

#[cfg(test)]
thread_local! {
    /// How many times the preview's paths were made on this thread.
    pub(super) static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Everything a prepared export is made from. The document is a copy, so
/// any edit, undo, AI change or other file shows as a difference; no
/// revision counter has to be kept in step.
#[derive(Debug, Clone, PartialEq)]
struct Inputs {
    doc: Document,
    fix: bool,
    profile: Option<MachineProfile>,
    format: String,
    gradients: GradientsAs,
}

/// A prepared export and the placement preview's paths, made from its model
/// the first time they are drawn: making them every frame took a second per
/// repaint on a large trace.
///
/// The paths depend on the model alone (the bed, the placement and the view
/// are applied as they are drawn), and there is no `DerefMut`: the model
/// can only change by replacing all of this, which drops the paths.
#[derive(Debug, Clone)]
pub(super) struct Shown {
    prepared: Prepared,
    paths: OnceCell<Vec<MachinePath>>,
    /// `None` for a model that is not simply what these would make.
    from: Option<Inputs>,
}

impl Shown {
    pub(super) fn prepare(
        doc: &Document,
        fix: bool,
        profile: Option<&MachineProfile>,
        format: &str,
        gradients: GradientsAs,
    ) -> Self {
        let inputs = Inputs {
            doc: doc.clone(),
            fix,
            profile: profile.cloned(),
            format: format.to_owned(),
            gradients,
        };
        Self {
            prepared: super::prepare_as(doc, fix, profile, format, gradients),
            paths: OnceCell::new(),
            from: Some(inputs),
        }
    }

    /// Would preparing from these make what is here again?
    pub(super) fn made_from(
        &self,
        doc: &Document,
        fix: bool,
        profile: Option<&MachineProfile>,
        format: &str,
        gradients: GradientsAs,
    ) -> bool {
        self.from.as_ref().is_some_and(|i| {
            i.fix == fix
                && i.format == format
                && i.gradients == gradients
                && i.profile.as_ref() == profile
                && i.doc == *doc
        })
    }

    pub(super) fn paths(&self) -> &[MachinePath] {
        self.paths.get_or_init(|| {
            #[cfg(test)]
            BUILT.set(BUILT.get() + 1);
            machine_paths(&self.prepared.model)
        })
    }
}

impl From<Prepared> for Shown {
    fn from(prepared: Prepared) -> Self {
        Self {
            prepared,
            paths: OnceCell::new(),
            from: None,
        }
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
        self.from = None;
        &mut self.prepared
    }
}
