// SPDX-License-Identifier: AGPL-3.0-or-later
//! Moving through a marking menu opened from the keyboard (#722). The menu
//! keeps the focus to itself: the arrows go round the ring and down the
//! list, Tab goes through everything, and Enter or Space press the focused
//! button (egui's own handling).

use egui::{FocusDirection, Id, Key};

/// The buttons that can take the focus, as drawn this frame: only the
/// enabled ones, so disabled actions are skipped.
#[derive(Default)]
pub struct Parts {
    /// Clockwise from the top.
    pub ring: Vec<Id>,
    /// Top to bottom.
    pub list: Vec<Id>,
    pub constrain: Option<Id>,
    /// The Constrain submenu's items; empty while it is closed.
    pub sub: Vec<Id>,
}

impl Parts {
    fn holds(&self, id: Id) -> bool {
        self.ring.contains(&id) || self.list.contains(&id) || self.sub.contains(&id)
    }
}

fn sub_open_id() -> Id {
    Id::unique("locus-marking-sub-open")
}

fn step(ids: &[Id], from: usize, by: isize) -> Option<Id> {
    let n = ids.len() as isize;
    ids.get((from as isize + by).rem_euclid(n.max(1)) as usize)
        .copied()
}

/// Act on this frame's keys. Returns true when Esc dismisses the menu.
/// `ran` is true when an action ran, and then nothing moves.
pub fn navigate(ctx: &egui::Context, p: &Parts, ran: bool) -> bool {
    let was_open = ctx.data_mut(|d| {
        let open = d.get_temp_mut_or(sub_open_id(), false);
        std::mem::replace(open, !p.sub.is_empty())
    });
    if ran {
        return false;
    }
    let key = ctx.input(|i| {
        [
            Key::Escape,
            Key::Tab,
            Key::ArrowUp,
            Key::ArrowDown,
            Key::ArrowLeft,
            Key::ArrowRight,
        ]
        .into_iter()
        .find(|k| i.key_pressed(*k))
        .map(|k| (k, i.modifiers.shift))
    });
    let focused = ctx.memory(|m| m.focused()).filter(|id| p.holds(*id));
    let focus = |id: Option<Id>| {
        if let Some(id) = id {
            ctx.memory_mut(|m| {
                m.request_focus(id);
                m.move_focus(FocusDirection::None);
            });
            ctx.request_repaint();
        }
    };
    let close_sub = || {
        egui::Popup::close_all(ctx);
        ctx.data_mut(|d| d.insert_temp(sub_open_id(), false));
        focus(p.constrain);
    };
    match key {
        Some((Key::Escape, _)) => {
            if was_open || !p.sub.is_empty() {
                close_sub();
                return false;
            }
            return true;
        }
        Some((Key::Tab, back)) => {
            let all: Vec<Id> = if p.sub.is_empty() {
                p.ring.iter().chain(&p.list).copied().collect()
            } else {
                p.sub.clone()
            };
            let to = match focused.and_then(|f| all.iter().position(|id| *id == f)) {
                Some(i) => step(&all, i, if back { -1 } else { 1 }),
                None => all.first().copied(),
            };
            focus(to);
            return false;
        }
        _ => {}
    }
    let Some(f) = focused else {
        // Just opened, or the focused button went away.
        focus(p.sub.first().or(p.ring.first()).or(p.list.first()).copied());
        return false;
    };
    let key = key.map(|(k, _)| k);
    let to = if let Some(i) = p.sub.iter().position(|id| *id == f) {
        match key {
            Some(Key::ArrowUp) => step(&p.sub, i, -1),
            Some(Key::ArrowDown) => step(&p.sub, i, 1),
            Some(Key::ArrowLeft) => {
                close_sub();
                return false;
            }
            _ => Some(f),
        }
    } else if !p.sub.is_empty() {
        // The submenu has just opened: into it.
        p.sub.first().copied()
    } else if let Some(i) = p.ring.iter().position(|id| *id == f) {
        match key {
            Some(Key::ArrowLeft) => step(&p.ring, i, -1),
            Some(Key::ArrowRight) => step(&p.ring, i, 1),
            Some(Key::ArrowDown) => p.list.first().copied().or(Some(f)),
            _ => Some(f),
        }
    } else {
        let i = p.list.iter().position(|id| *id == f).unwrap_or(0);
        match key {
            Some(Key::ArrowUp) if i == 0 => p.ring.first().copied().or(Some(f)),
            Some(Key::ArrowUp) => step(&p.list, i, -1),
            Some(Key::ArrowDown) if i + 1 < p.list.len() => step(&p.list, i, 1),
            Some(Key::ArrowRight) if Some(f) == p.constrain => {
                // egui's menu popup hangs off its button's id.
                egui::Popup::open_id(ctx, f.with("popup"));
                Some(f)
            }
            _ => Some(f),
        }
    };
    // Also when nothing moved: egui's own arrow handling must not.
    if key.is_some() || to != Some(f) {
        focus(to);
    }
    false
}

/// The menu is closing: give the focus back if it is still on one of its
/// buttons (an action may have put it in a dialog's field).
pub fn finish(ctx: &egui::Context, p: &Parts) {
    ctx.memory_mut(|m| {
        if let Some(f) = m.focused().filter(|id| p.holds(*id)) {
            m.surrender_focus(f);
        }
    });
    ctx.data_mut(|d| d.remove_temp::<bool>(sub_open_id()));
}
