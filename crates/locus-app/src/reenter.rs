// SPDX-License-Identifier: AGPL-3.0-or-later

//! The pointer's position after a window closes over a still mouse (#855).
//!
//! On Windows, winit says the pointer has entered a window but gives no
//! position when it is where the window last saw it, so egui thinks there is
//! no pointer and the next click lands nowhere. The position winit left out
//! is exactly that last one, so it is said again, on Windows only.
//!
//! [`Reenter`] decides; the winit handler that asks it is in [`run`].

/// A window event, as far as this cares.
#[derive(Debug, Clone, Copy)]
pub enum Seen<D, P> {
    Entered,
    Moved(D, P),
    Left,
    /// A button or the wheel: needs a position before it.
    Acted,
    Destroyed,
    Other,
}

/// Which windows have a pointer whose position they haven't been told.
#[derive(Debug)]
pub struct Reenter<W, D, P> {
    last: Vec<(W, D, P)>,
    waiting: Vec<W>,
}

impl<W, D, P> Default for Reenter<W, D, P> {
    fn default() -> Self {
        Self {
            last: Vec::new(),
            waiting: Vec::new(),
        }
    }
}

impl<W: Copy + PartialEq, D: Copy, P: Copy> Reenter<W, D, P> {
    /// Note an event of `window`. A move to deliver *before* it, if any.
    ///
    /// The position is not said at once on entering: a pointer that did move
    /// is told by the events that follow, and the old position must not come
    /// before the new one.
    pub fn event(&mut self, window: W, seen: Seen<D, P>) -> Option<(D, P)> {
        match seen {
            Seen::Entered => {
                if !self.waiting.contains(&window) {
                    self.waiting.push(window);
                }
                None
            }
            Seen::Moved(device, position) => {
                self.forget(window);
                self.last.push((window, device, position));
                None
            }
            Seen::Left => {
                self.waiting.retain(|w| *w != window);
                None
            }
            Seen::Acted => {
                let waited = self.waiting.contains(&window);
                self.waiting.retain(|w| *w != window);
                waited.then(|| self.position(window)).flatten()
            }
            Seen::Destroyed => {
                self.forget(window);
                None
            }
            Seen::Other => None,
        }
    }

    /// The event queue is empty: the moves no window was sent.
    pub fn idle(&mut self) -> Vec<(W, D, P)> {
        let waiting = std::mem::take(&mut self.waiting);
        waiting
            .into_iter()
            .filter_map(|w| self.position(w).map(|(d, p)| (w, d, p)))
            .collect()
    }

    fn position(&self, window: W) -> Option<(D, P)> {
        let found = self.last.iter().find(|(w, ..)| *w == window);
        found.map(|(_, d, p)| (*d, *p))
    }

    fn forget(&mut self, window: W) {
        self.last.retain(|(w, ..)| *w != window);
        self.waiting.retain(|w| *w != window);
    }
}

#[cfg(windows)]
pub use windows::run;

#[cfg(windows)]
mod windows {
    use super::{Reenter, Seen};
    use eframe::UserEvent;
    use winit::application::ApplicationHandler;
    use winit::dpi::PhysicalPosition;
    use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::platform::run_on_demand::EventLoopExtRunOnDemand as _;
    use winit::window::WindowId;

    /// eframe's application, told the positions winit leaves out.
    struct Handler<'a> {
        eframe: eframe::EframeWinitApplication<'a>,
        pointer: Reenter<WindowId, DeviceId, PhysicalPosition<f64>>,
    }

    impl Handler<'_> {
        fn moved(
            &mut self,
            event_loop: &ActiveEventLoop,
            window: WindowId,
            device_id: DeviceId,
            position: PhysicalPosition<f64>,
        ) {
            let event = WindowEvent::CursorMoved {
                device_id,
                position,
            };
            self.eframe.window_event(event_loop, window, event);
        }
    }

    impl ApplicationHandler<UserEvent> for Handler<'_> {
        fn window_event(
            &mut self,
            event_loop: &ActiveEventLoop,
            window: WindowId,
            event: WindowEvent,
        ) {
            let seen = match &event {
                WindowEvent::CursorEntered { .. } => Seen::Entered,
                WindowEvent::CursorMoved {
                    device_id,
                    position,
                } => Seen::Moved(*device_id, *position),
                WindowEvent::CursorLeft { .. } => Seen::Left,
                WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } => Seen::Acted,
                WindowEvent::Destroyed => Seen::Destroyed,
                _ => Seen::Other,
            };
            if let Some((device, position)) = self.pointer.event(window, seen) {
                self.moved(event_loop, window, device, position);
            }
            self.eframe.window_event(event_loop, window, event);
        }

        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            for (window, device, position) in self.pointer.idle() {
                self.moved(event_loop, window, device, position);
            }
            self.eframe.about_to_wait(event_loop);
        }

        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            self.eframe.resumed(event_loop);
        }

        fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
            self.eframe.new_events(event_loop, cause);
        }

        fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
            self.eframe.user_event(event_loop, event);
        }

        fn device_event(
            &mut self,
            event_loop: &ActiveEventLoop,
            device: DeviceId,
            event: DeviceEvent,
        ) {
            self.eframe.device_event(event_loop, device, event);
        }

        fn suspended(&mut self, event_loop: &ActiveEventLoop) {
            self.eframe.suspended(event_loop);
        }

        fn exiting(&mut self, event_loop: &ActiveEventLoop) {
            self.eframe.exiting(event_loop);
        }

        fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
            self.eframe.memory_warning(event_loop);
        }
    }

    /// [`eframe::run_native`] with the handler above around eframe's.
    ///
    /// eframe keeps its own error to itself on this path, so a start that
    /// never made the app is reported as one, and noted by `failed`.
    pub fn run(
        app_name: &str,
        options: eframe::NativeOptions,
        creator: eframe::AppCreator<'static>,
        failed: impl FnOnce(),
    ) -> eframe::Result {
        let mut event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
        let started = std::rc::Rc::new(std::cell::Cell::new(false));
        let made = started.clone();
        let creator: eframe::AppCreator<'static> = Box::new(move |cc| {
            let app = creator(cc)?;
            made.set(true);
            Ok(app)
        });
        let mut handler = Handler {
            eframe: eframe::create_native(app_name, options, creator, &event_loop),
            pointer: Reenter::default(),
        };
        event_loop.run_app_on_demand(&mut handler)?;
        if !started.get() {
            failed();
            return Err(eframe::Error::AppCreation("Locus could not start".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Pointer = Reenter<u8, u8, i32>;

    fn moved(p: &mut Pointer, window: u8, at: i32) {
        assert_eq!(p.event(window, Seen::Moved(1, at)), None);
    }

    /// A window closes over a still mouse: entered, and nothing more.
    #[test]
    fn a_still_pointer_is_said_again_when_idle() {
        let mut p = Pointer::default();
        moved(&mut p, 1, 40);
        p.event(1, Seen::Left);
        assert_eq!(p.event(1, Seen::Entered), None);
        assert_eq!(p.idle(), [(1, 1, 40)]);
        assert_eq!(p.idle(), []);
    }

    /// A click already queued gets the position first.
    #[test]
    fn a_click_before_idle_has_the_position_before_it() {
        let mut p = Pointer::default();
        moved(&mut p, 1, 40);
        p.event(1, Seen::Left);
        p.event(1, Seen::Entered);
        assert_eq!(p.event(1, Seen::Acted), Some((1, 40)));
        assert_eq!(p.event(1, Seen::Acted), None);
        assert_eq!(p.idle(), []);
    }

    /// A pointer that moved in is told by its own event, never the old one,
    /// whatever comes between (winit can send the modifiers).
    #[test]
    fn a_pointer_that_moved_is_not_sent_the_old_position() {
        let mut p = Pointer::default();
        moved(&mut p, 1, 40);
        p.event(1, Seen::Left);
        p.event(1, Seen::Entered);
        assert_eq!(p.event(1, Seen::Other), None);
        moved(&mut p, 1, 90);
        assert_eq!(p.event(1, Seen::Acted), None);
        assert_eq!(p.idle(), []);
    }

    /// Gone again, closed, or never seen: nothing is made up.
    #[test]
    fn nothing_is_said_for_a_pointer_that_is_not_there() {
        let mut p = Pointer::default();
        p.event(1, Seen::Entered);
        assert_eq!(p.idle(), []);
        moved(&mut p, 1, 40);
        p.event(1, Seen::Entered);
        p.event(1, Seen::Left);
        assert_eq!(p.idle(), []);
        p.event(1, Seen::Destroyed);
        p.event(1, Seen::Entered);
        assert_eq!(p.idle(), []);
    }

    /// Each window keeps its own position.
    #[test]
    fn windows_are_kept_apart() {
        let mut p = Pointer::default();
        moved(&mut p, 1, 10);
        moved(&mut p, 2, 20);
        p.event(2, Seen::Entered);
        assert_eq!(p.event(1, Seen::Acted), None);
        assert_eq!(p.idle(), [(2, 1, 20)]);
    }

    /// The handler must be given winit's own types: a second winit in the
    /// build would be another library entirely.
    #[test]
    fn there_is_only_one_winit() {
        let lock = include_str!("../../../Cargo.lock");
        assert_eq!(
            lock.matches("name = \"winit\"\n").count()
                + lock.matches("name = \"winit\"\r\n").count(),
            1
        );
    }
}
