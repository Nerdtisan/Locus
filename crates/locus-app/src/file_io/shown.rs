//! What the Export window shows of a prepared export, kept with it (#837).

use std::cell::OnceCell;
use std::ops::Deref;

use locus_export::prepare::Prepared;

use crate::views::canvas::{MachinePath, machine_paths};

#[cfg(test)]
thread_local! {
    /// How many times the preview's paths were made on this thread.
    pub(super) static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
}

impl Shown {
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
        }
    }
}

impl Deref for Shown {
    type Target = Prepared;

    fn deref(&self) -> &Prepared {
        &self.prepared
    }
}

/// For tests that fake a finding; it drops the paths like a replacement.
#[cfg(test)]
impl std::ops::DerefMut for Shown {
    fn deref_mut(&mut self) -> &mut Prepared {
        self.paths = OnceCell::new();
        &mut self.prepared
    }
}
