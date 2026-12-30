// SPDX-License-Identifier: AGPL-3.0-or-later

//! One piece of work off the UI thread: an export (#837) or an open (#1041).
//!
//! The desktop runs it on a thread of its own. The web build has none, so it
//! runs on the second time it is asked for, after a frame has been drawn to
//! say what is being waited for. The core crates stay free of threads (§3).
//! A thread can't be stopped: an answer nobody wants any more is thrown away
//! when it arrives.

use std::time::Duration;

/// Where a piece of work has got to.
pub(super) enum Poll<T> {
    Waiting,
    Done(T),
    /// It ended without an answer.
    Died,
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct Job<T> {
    rx: std::sync::mpsc::Receiver<T>,
    /// An answer [`Job::wait`] already has.
    early: Option<T>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + 'static> Job<T> {
    /// Start `work`; `ctx` is asked for a repaint when it is done.
    pub(super) fn start(ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let early = None;
        #[cfg(test)]
        if !test_hooks::THREADED.get() {
            return Self {
                rx,
                early: Some(work()),
            };
        }
        #[cfg(test)]
        let (hold, die) = (
            test_hooks::HOLD.with_borrow_mut(Option::take),
            test_hooks::DIE.take(),
        );
        let ctx = ctx.clone();
        // A thread that can't start drops `tx`, which reads as `Died`.
        let _ = std::thread::Builder::new()
            .name("locus-work".to_owned())
            .spawn(move || {
                #[cfg(test)]
                {
                    if let Some(go) = hold {
                        let _ = go.recv();
                    }
                    assert!(!die, "a test ends this worker");
                }
                let _ = tx.send(work());
                ctx.request_repaint();
            });
        Self { rx, early }
    }

    /// Give a quick answer the chance to be there before anything is drawn.
    pub(super) fn wait(&mut self, at_most: Duration) {
        #[cfg(test)]
        if test_hooks::THREADED.get() && !test_hooks::QUICK_DONE.get() {
            return;
        }
        if self.early.is_none() {
            self.early = self.rx.recv_timeout(at_most).ok();
        }
    }

    /// The wait has been shown: nothing to do where there are threads.
    #[allow(clippy::unused_self)]
    pub(super) fn said(&mut self) {}

    pub(super) fn poll(&mut self) -> Poll<T> {
        use std::sync::mpsc::TryRecvError;
        if let Some(done) = self.early.take() {
            return Poll::Done(done);
        }
        match self.rx.try_recv() {
            Ok(done) => Poll::Done(done),
            Err(TryRecvError::Empty) => Poll::Waiting,
            Err(TryRecvError::Disconnected) => Poll::Died,
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) struct Job<T> {
    work: Option<Box<dyn FnOnce() -> T>>,
    /// A frame has had the chance to say what is happening.
    told: bool,
}

#[cfg(target_arch = "wasm32")]
impl<T> Job<T> {
    pub(super) fn start(ctx: &egui::Context, work: impl FnOnce() -> T + 'static) -> Self {
        ctx.request_repaint();
        Self {
            work: Some(Box::new(work)),
            told: false,
        }
    }

    pub(super) fn wait(&mut self, _: Duration) {}

    /// A frame says what is being waited for: the work may run on the next.
    pub(super) fn said(&mut self) {
        self.told = true;
    }

    pub(super) fn poll(&mut self) -> Poll<T> {
        if !self.told {
            return Poll::Waiting;
        }
        self.work
            .take()
            .map_or(Poll::Died, |work| Poll::Done(work()))
    }
}

impl<T> std::fmt::Debug for Job<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Job")
    }
}

#[cfg(test)]
pub(crate) mod test_hooks {
    use std::cell::{Cell, RefCell};
    use std::sync::mpsc::Receiver;

    thread_local! {
        /// Work runs on the calling thread unless a test asks for threads,
        /// so the other tests see each answer at once.
        pub(crate) static THREADED: Cell<bool> = const { Cell::new(false) };
        /// Wait for a quick answer as the app does, threads or not.
        pub(crate) static QUICK_DONE: Cell<bool> = const { Cell::new(false) };
        /// The next work waits for this before it starts.
        pub(crate) static HOLD: RefCell<Option<Receiver<()>>> = const { RefCell::new(None) };
        /// The next work panics.
        pub(crate) static DIE: Cell<bool> = const { Cell::new(false) };
    }
}
