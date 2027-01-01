// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Colours pane (#623): colour schemes, each a name and named colours.
//!
//! Schemes are a kind of the user library (ADR 0020), so they aren't part
//! of the document and editing them is not undoable. Using a colour is a
//! command, one undo step (SPEC §11), and copies the colour: nothing in a
//! document refers to a scheme. The chosen scheme's colours are also under
//! every colour picker (`theme::swatch_sized`).

use crate::settings::Settings;
use crate::state::AppState;
use crate::theme;
use crate::views::colours_make::{Done, Made, Maker, START};
use egui::{RichText, ScrollArea, TextEdit, Ui};
use locus_export::library::{
    LibColour, LibScheme, Library, MAX_NAME, MAX_SCHEME_COLOURS, MAX_SCHEMES,
};

/// The scheme shown: the chosen one while it exists, else the first.
#[must_use]
pub fn chosen(settings: &Settings) -> Option<&LibScheme> {
    let all = &settings.library.schemes;
    all.iter()
        .find(|s| Some(s.uid) == settings.scheme)
        .or_else(|| all.first())
}

/// The first few colours of a scheme, as a small picture.
pub fn strip(ui: &mut Ui, colours: &[LibColour]) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(48.0, 14.0), egui::Sense::hover());
    let shown = &colours[..colours.len().min(6)];
    let w = rect.width() / shown.len().max(1) as f32;
    for (i, c) in shown.iter().enumerate() {
        let min = rect.min + egui::vec2(w * i as f32, 0.0);
        let [r, g, b] = c.rgb;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(min, egui::vec2(w, rect.height())),
            0.0,
            egui::Color32::from_rgb(r, g, b),
        );
    }
}

/// A scheme as it is being edited. It goes into the library once the edit
/// is over, so a drag in the picker or a typed name is one write.
#[derive(Debug, Clone)]
struct Draft {
    shown: LibScheme,
    /// The library's, as it was when `shown` was taken from it.
    stored: LibScheme,
}

/// Transient pane state.
#[derive(Debug, Default)]
pub struct ColoursView {
    draft: Option<Draft>,
    /// The scheme that asked to be deleted.
    confirm: Option<u64>,
    /// "Make a scheme" (#623, #1085), while its window is open.
    maker: Option<Maker>,
    /// The window was just asked for: it comes to the front.
    front: bool,
    /// The colour the maker was last left on.
    last: Option<[u8; 3]>,
}

/// What a button asks for, done after the pane is drawn.
#[derive(Clone, Copy)]
enum Do {
    Choose(u64),
    New,
    Duplicate,
    Move(isize),
    Ask,
    Delete,
    Keep,
    /// Opens "Make a scheme".
    Make,
}

impl ColoursView {
    pub fn ui(&mut self, ui: &mut Ui, app: &mut AppState, settings: &mut Settings) {
        let mut todo = None;
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                crate::theme::follow_focus_in(ui, |ui| {
                    todo = self.schemes_ui(ui, settings);
                    if let Some(s) = chosen(settings) {
                        self.follow(s);
                        ui.separator();
                        self.colours_ui(ui, app);
                    } else {
                        self.draft = None;
                        ui.add_space(4.0);
                        ui.weak(
                            "A scheme is a set of colours to pick from. \
                         Its colours also show under every colour picker.",
                        );
                    }
                })
            });
        let settled = crate::views::style::settled(ui, app.view.canvas_id)
            && !egui::Popup::is_any_open(ui.ctx());
        if settled || todo.is_some() {
            self.commit(&mut settings.library);
        }
        if let Some(todo) = todo {
            self.act(todo, settings);
        }
    }

    /// The "Make a scheme" window, while it is open. Not modal: the drawing
    /// is clicked to choose what "The selection" shows.
    pub fn maker_window(&mut self, ctx: &egui::Context, app: &AppState, settings: &mut Settings) {
        let room = settings.library.schemes.len() < MAX_SCHEMES;
        let front = std::mem::take(&mut self.front);
        let Some(maker) = &mut self.maker else {
            return;
        };
        let (mut open, mut done) = (true, None);
        crate::dialog::Dialog::new("Make a scheme")
            // Nothing to keep clear of: it opens where it was last left.
            .beside(egui::Rect::NOTHING)
            .front(front)
            .open(&mut open)
            .collapsible(false)
            .default_size([440.0, 540.0])
            .min_size([300.0, 260.0])
            .show(ctx, |ui| {
                done = maker.ui(ui, app, room);
                // After the boxes, which take an Esc of their own.
                if done.is_none() && crate::dialog::closes(ui) {
                    done = Some(Done::Cancel);
                }
            });
        match done {
            Some(Done::Save(made)) => self.keep(made, settings),
            Some(Done::Cancel) => self.close_maker(),
            None if !open => self.close_maker(),
            None => {}
        }
    }

    fn close_maker(&mut self) {
        if let Some(colour) = self.maker.take().and_then(|m| m.colour()) {
            self.last = Some(colour);
        }
    }

    /// Saves what was made as an ordinary scheme, and shows it.
    fn keep(&mut self, made: Made, settings: &mut Settings) {
        let list = &mut settings.library.schemes;
        if list.len() >= MAX_SCHEMES {
            return;
        }
        let uid = next_uid(list);
        list.push(LibScheme {
            uid,
            name: free_name(&made.name, list),
            colours: made.colours,
        });
        settings.scheme = Some(uid);
        self.close_maker();
    }

    /// Takes `stored` for editing, unless it is being edited already. A
    /// scheme that changed in the library meanwhile (an import, another
    /// computer) is shown as it is now.
    fn follow(&mut self, stored: &LibScheme) {
        if self.draft.as_ref().is_none_or(|d| d.stored != *stored) {
            self.draft = Some(Draft {
                shown: stored.clone(),
                stored: stored.clone(),
            });
        }
    }

    /// Writes the edit into the library, if there is one.
    fn commit(&mut self, lib: &mut Library) {
        let Some(d) = &mut self.draft else {
            return;
        };
        if d.shown == d.stored {
            return;
        }
        let Some(slot) = lib.schemes.iter_mut().find(|s| s.uid == d.stored.uid) else {
            self.draft = None;
            return;
        };
        d.shown.name = clean(&d.shown.name);
        if d.shown.name.is_empty() {
            d.shown.name.clone_from(&d.stored.name);
        }
        for c in &mut d.shown.colours {
            c.name = clean(&c.name);
        }
        slot.clone_from(&d.shown);
        d.stored.clone_from(&d.shown);
    }

    fn act(&mut self, what: Do, settings: &mut Settings) {
        let at = chosen(settings).map(|s| s.uid);
        let list = &mut settings.library.schemes;
        let at = at.and_then(|uid| list.iter().position(|s| s.uid == uid));
        self.confirm = None;
        match what {
            Do::Choose(uid) => settings.scheme = Some(uid),
            Do::New if list.len() < MAX_SCHEMES => {
                let uid = next_uid(list);
                list.push(LibScheme {
                    uid,
                    name: free_name("Scheme", list),
                    colours: Vec::new(),
                });
                settings.scheme = Some(uid);
            }
            Do::Duplicate if list.len() < MAX_SCHEMES => {
                if let Some(i) = at {
                    let mut copy = list[i].clone();
                    copy.uid = next_uid(list);
                    copy.name = free_name(&copy.name, list);
                    settings.scheme = Some(copy.uid);
                    list.insert(i + 1, copy);
                }
            }
            Do::Move(by) => {
                if let Some(i) = at
                    && let Some(j) = i.checked_add_signed(by).filter(|j| *j < list.len())
                {
                    list.swap(i, j);
                    // The first is shown until one is chosen: keep this one.
                    settings.scheme = Some(list[j].uid);
                }
            }
            Do::Ask => self.confirm = at.map(|i| list[i].uid),
            Do::Delete => {
                if let Some(i) = at {
                    list.remove(i);
                    settings.scheme = list.get(i).or_else(|| list.last()).map(|s| s.uid);
                }
            }
            Do::Make => {
                let last = self.last.unwrap_or(START);
                self.maker.get_or_insert_with(|| Maker::new(last));
                self.front = true;
            }
            Do::New | Do::Duplicate | Do::Keep => {}
        }
    }

    fn schemes_ui(&self, ui: &mut Ui, settings: &Settings) -> Option<Do> {
        let mut todo = None;
        // On the heading's line: in the row under the list it wraps in the
        // docked pane, and pushes the colours out of a short one.
        ui.scope(|ui| {
            // Set before the row, which takes its height as it starts.
            ui.spacing_mut().interact_size.y = 0.0;
            ui.horizontal(|ui| {
                ui.label(RichText::new("SCHEMES").small().strong());
                if ui
                    .add(egui::Button::new("Make a scheme…").small())
                    .on_hover_text("From a colour, the selection or the whole drawing")
                    .clicked()
                {
                    todo = Some(Do::Make);
                }
            });
        });
        let all = &settings.library.schemes;
        let on = chosen(settings).map(|s| s.uid);
        for s in all {
            ui.horizontal(|ui| {
                strip(ui, &s.colours);
                if ui.selectable_label(Some(s.uid) == on, &s.name).clicked() {
                    todo = Some(Do::Choose(s.uid));
                }
            });
        }
        let at = all.iter().position(|s| Some(s.uid) == on);
        let room = all.len() < MAX_SCHEMES;
        ui.horizontal_wrapped(|ui| {
            let button = |ui: &mut Ui, on: bool, text: &str, tip: &str| {
                ui.add_enabled(on, egui::Button::new(text))
                    .on_hover_text(tip)
                    .clicked()
            };
            if button(ui, room, "New", "Add an empty colour scheme") {
                todo = Some(Do::New);
            }
            if button(
                ui,
                room && at.is_some(),
                "Duplicate",
                "Add a copy of this scheme",
            ) {
                todo = Some(Do::Duplicate);
            }
            if button(
                ui,
                at.is_some_and(|i| i > 0),
                "↑",
                "Move this scheme up the list",
            ) {
                todo = Some(Do::Move(-1));
            }
            if button(
                ui,
                at.is_some_and(|i| i + 1 < all.len()),
                "↓",
                "Move this scheme down the list",
            ) {
                todo = Some(Do::Move(1));
            }
            if button(ui, at.is_some(), "Delete…", "Delete this scheme") {
                todo = Some(Do::Ask);
            }
        });
        if let Some(s) = chosen(settings).filter(|s| Some(s.uid) == self.confirm) {
            ui.label(format!(
                "Delete “{}”? Drawings that use its colours keep them. This can't be undone.",
                s.name
            ));
            ui.horizontal(|ui| {
                if ui.button("Delete").clicked() {
                    todo = Some(Do::Delete);
                }
                if ui.button("Cancel").clicked() {
                    todo = Some(Do::Keep);
                }
            });
        }
        todo
    }

    fn colours_ui(&mut self, ui: &mut Ui, app: &mut AppState) {
        let Some(d) = &mut self.draft else {
            return;
        };
        let s = &mut d.shown;
        ui.horizontal(|ui| {
            ui.label("Name");
            let name = ui.add(
                TextEdit::singleline(&mut s.name)
                    .char_limit(MAX_NAME)
                    .desired_width(f32::INFINITY),
            );
            theme::named(name, "Scheme name");
        });
        if s.colours.is_empty() {
            ui.weak("No colours yet.");
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                for (i, c) in s.colours.iter().enumerate() {
                    let id = egui::Id::unique(("locus.colours.tile", i));
                    let tile = theme::colour_tile(ui, id, c, 24.0, false);
                    // Two of a scheme's colours may be the same.
                    let tile =
                        theme::named(tile, &format!("Colour {}, {}", i + 1, theme::hex(c.rgb)));
                    if tile.clicked() {
                        app.apply_scheme_colour(c.rgb, theme::modifiers_at_click(ui).shift);
                    }
                }
            });
            ui.weak("Click a colour to fill the selection. Shift+click for its outline.");
        }
        ui.add_space(6.0);
        ui.label(RichText::new("EDIT COLOURS").small().strong());
        let n = s.colours.len();
        let (mut swap, mut remove) = (None, None);
        for (i, c) in s.colours.iter_mut().enumerate() {
            ui.push_id(("colour", i), |ui| {
                ui.horizontal(|ui| {
                    let swatch = theme::swatch(ui, &mut c.rgb);
                    theme::named(swatch, &format!("Change colour {}", i + 1));
                    let hex = hex_box(ui, &mut c.rgb);
                    theme::named(hex, &format!("Hex of colour {}", i + 1));
                    let name = ui.add(
                        TextEdit::singleline(&mut c.name)
                            .char_limit(MAX_NAME)
                            .hint_text("Name")
                            .desired_width((ui.available_width() - 84.0).max(50.0)),
                    );
                    theme::named(name, &format!("Name of colour {}", i + 1));
                    let up = ui
                        .add_enabled(i > 0, egui::Button::new("↑").small())
                        .on_hover_text("Move up");
                    if theme::named(up, &format!("Move colour {} up", i + 1)).clicked() {
                        swap = Some(i - 1);
                    }
                    let down = ui
                        .add_enabled(i + 1 < n, egui::Button::new("↓").small())
                        .on_hover_text("Move down");
                    if theme::named(down, &format!("Move colour {} down", i + 1)).clicked() {
                        swap = Some(i);
                    }
                    let x = ui.small_button("✕").on_hover_text("Remove");
                    if theme::named(x, &format!("Remove colour {}", i + 1)).clicked() {
                        remove = Some(i);
                    }
                });
            });
        }
        if let Some(i) = swap {
            s.colours.swap(i, i + 1);
        }
        if let Some(i) = remove {
            s.colours.remove(i);
        }
        if ui
            .add_enabled(n < MAX_SCHEME_COLOURS, egui::Button::new("Add colour"))
            .on_disabled_hover_text("A scheme holds 256 colours")
            .clicked()
        {
            let rgb = s.colours.last().map_or([31, 111, 209], |c| c.rgb);
            s.colours.push(LibColour {
                name: String::new(),
                rgb,
            });
        }
    }
}

/// A colour as `#rrggbb` text. It is the colour's own text until it is
/// being typed in, so a change from the picker shows at once; a half-typed or
/// wrong value changes nothing and is put back when the box is left.
///
/// Shared by the Colours pane and every colour picker (#808); the box is
/// named for screen readers. A code that is no colour says so beside the box
/// once it is left (or Enter is pressed), and changes nothing.
pub(crate) fn hex_box(ui: &mut Ui, rgb: &mut [u8; 3]) -> egui::Response {
    let id = ui.make_persistent_id("hex");
    let focused = ui.memory(|m| m.has_focus(id));
    // egui drops the keyboard on Esc before the frame runs, so "had it a
    // frame ago" is how the box knows Esc was pressed in it.
    let had_before = ui.data(|d| d.get_temp::<bool>(id.with("had")).unwrap_or(false));
    // A colour that is neither what the box was given last time nor what it
    // gave back was changed by something else (a click in another window, an
    // undo): what was typed is spent, and must not go on again when the box
    // is left (#1081). Typing that the caller takes, holds or only previews
    // comes back as one of the two.
    let (seen, came) = (id.with("seen"), *rgb);
    if ui
        .data(|d| d.get_temp::<([u8; 3], [u8; 3])>(seen))
        .is_some_and(|(given, gave)| came != given && came != gave)
    {
        ui.data_mut(|d| d.remove_temp::<String>(id));
    }
    // What was typed, kept to judge when the box is left (it is dropped then).
    let typed = ui.data(|d| d.get_temp::<String>(id));
    if !focused {
        ui.data_mut(|d| d.remove_temp::<String>(id));
    }
    let mut text = ui
        .data(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| theme::hex(*rgb));
    // Esc in the box puts back the colour from before typing and keeps the
    // picker open (a second Esc closes it); taken before the box sees it.
    let orig_id = id.with("orig");
    let mut reverted = false;
    if (focused || had_before)
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        if let Some(orig) = ui.data(|d| d.get_temp::<[u8; 3]>(orig_id)) {
            *rgb = orig;
        }
        ui.memory_mut(|m| m.surrender_focus(id));
        ui.data_mut(|d| d.remove_temp::<String>(id));
        reverted = true;
        text = theme::hex(*rgb);
    }
    // A paste applies a code of any length at once (#808).
    let pasted = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
    let r = ui.add(
        TextEdit::singleline(&mut text)
            .id(id)
            // Room for a pasted " #rrggbb\n"; `parse_hex` trims it.
            .char_limit(16)
            .font(egui::TextStyle::Monospace)
            .desired_width(64.0),
    );
    let had = ui.data(|d| d.get_temp::<bool>(id.with("had")).unwrap_or(false));
    let has = r.has_focus();
    ui.data_mut(|d| d.insert_temp(id.with("had"), has));
    if has && !had {
        ui.data_mut(|d| d.insert_temp(orig_id, *rgb));
        // Select it all, so typing or pasting replaces the colour (a full
        // box with the cursor at its end took no paste at all).
        let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(text.chars().count()),
            )));
        state.store(ui.ctx(), id);
    }
    let enter = r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    let left = !reverted && (r.lost_focus() || enter);
    // Six digits apply as they are typed; three only once the box is left,
    // Enter is pressed or a code is pasted, or "#ff0000" would flash yellow
    // as it passes "#ff0".
    let live = pasted || left || is_full_hex(&text);
    if !reverted
        && live
        && (r.changed() || left)
        && let Some(parsed) = parse_hex(if left {
            typed.as_deref().unwrap_or(&text)
        } else {
            &text
        })
    {
        *rgb = parsed;
    }
    let bad = id.with("bad");
    if left {
        let said = typed.as_deref().unwrap_or(&text);
        let wrong = parse_hex(said).is_none() && !said.trim().is_empty();
        ui.data_mut(|d| d.insert_temp(bad, wrong));
    } else if r.has_focus() {
        ui.data_mut(|d| d.remove_temp::<bool>(bad));
    }
    if ui.data(|d| d.get_temp::<bool>(bad)).unwrap_or(false) {
        ui.colored_label(ui.visuals().error_fg_color, "Not a colour code")
            .on_hover_text("Type 3 or 6 digits, such as #1f6fd1 or 1f6");
    }
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, text));
    }
    ui.data_mut(|d| d.insert_temp(seen, (came, *rgb)));
    theme::named(r, "Hex colour code")
}

/// Six digits, with or without the `#`.
fn is_full_hex(text: &str) -> bool {
    text.trim().trim_start_matches('#').len() == 6
}

/// `#rrggbb`, `rrggbb`, `#rgb` or `rgb`.
fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let t = text.trim().trim_start_matches('#');
    if !t.is_ascii() || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let pair = |i: usize| u8::from_str_radix(t.get(i..i + 2)?, 16).ok();
    let one = |i: usize| u8::from_str_radix(t.get(i..=i)?, 16).ok().map(|d| d * 17);
    match t.len() {
        6 => Some([pair(0)?, pair(2)?, pair(4)?]),
        3 => Some([one(0)?, one(1)?, one(2)?]),
        _ => None,
    }
}

/// A typed name as the library takes it.
pub(super) fn clean(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    kept.trim().to_owned()
}

fn next_uid(list: &[LibScheme]) -> u64 {
    let top = list.iter().map(|s| s.uid).max().unwrap_or(0);
    top.checked_add(1).unwrap_or_else(|| {
        // A file gave one the largest uid there is: take the first free.
        (1..)
            .find(|u| !list.iter().any(|s| s.uid == *u))
            .unwrap_or(1)
    })
}

/// `name`, or "name 2", "name 3"…: the first no scheme has.
fn free_name(name: &str, list: &[LibScheme]) -> String {
    let free = |n: &str| !list.iter().any(|s| s.name == n);
    if free(name) {
        return name.to_owned();
    }
    (2..)
        .map(|n| {
            let tail = format!(" {n}");
            let base: String = name.chars().take(MAX_NAME - tail.len()).collect();
            format!("{}{tail}", base.trim_end())
        })
        .find(|n| free(n))
        .unwrap_or_else(|| name.to_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    fn settings_with(names: &[&str]) -> Settings {
        let mut s = Settings::default();
        s.library.schemes = names
            .iter()
            .zip(1..)
            .map(|(n, uid)| LibScheme {
                uid,
                name: (*n).to_owned(),
                colours: Vec::new(),
            })
            .collect();
        s
    }

    fn names(s: &Settings) -> Vec<&str> {
        s.library.schemes.iter().map(|s| s.name.as_str()).collect()
    }

    /// #1043: the drawing having the keyboard holds no edit back.
    #[test]
    fn an_edit_is_written_while_the_drawing_has_the_keyboard() {
        let mut v = ColoursView::default();
        let mut s = settings_with(&["a"]);
        let mut app = AppState::default();
        let canvas = egui::Id::unique("test.canvas");
        app.view.canvas_id = Some(canvas);
        let ctx = egui::Context::default();
        for pass in 0..3 {
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    let at = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(4.0));
                    let r = ui.interact(at, canvas, egui::Sense::click_and_drag());
                    r.request_focus();
                    v.ui(ui, &mut app, &mut s);
                })
                .cleared();
            if pass == 0
                && let Some(d) = &mut v.draft
            {
                "b".clone_into(&mut d.shown.name);
            }
        }
        assert_eq!(names(&s), ["b"]);
    }

    #[test]
    fn schemes_are_made_copied_moved_and_deleted() {
        let mut v = ColoursView::default();
        let mut s = Settings::default();
        v.act(Do::New, &mut s);
        v.act(Do::New, &mut s);
        assert_eq!(names(&s), ["Scheme", "Scheme 2"]);
        assert_eq!(chosen(&s).unwrap().name, "Scheme 2");
        v.act(Do::Choose(1), &mut s);
        v.act(Do::Duplicate, &mut s);
        assert_eq!(names(&s), ["Scheme", "Scheme 3", "Scheme 2"]);
        v.act(Do::Move(1), &mut s);
        assert_eq!(names(&s), ["Scheme", "Scheme 2", "Scheme 3"]);
        assert_eq!(chosen(&s).unwrap().name, "Scheme 3");
        v.act(Do::Delete, &mut s);
        assert_eq!(names(&s), ["Scheme", "Scheme 2"]);
        assert_eq!(chosen(&s).unwrap().name, "Scheme 2");
    }

    #[test]
    fn a_made_scheme_is_saved_under_a_free_name_and_shown() {
        let mut v = ColoursView {
            maker: Some(Maker::default()),
            ..ColoursView::default()
        };
        let mut s = settings_with(&["Opposite"]);
        let colour = LibColour {
            name: String::new(),
            rgb: [1, 2, 3],
        };
        let made = Made {
            name: "Opposite".to_owned(),
            colours: vec![colour.clone()],
        };
        v.keep(made, &mut s);
        assert_eq!(names(&s), ["Opposite", "Opposite 2"]);
        assert_eq!(chosen(&s).unwrap().colours, [colour]);
        assert!(v.maker.is_none());
    }

    #[test]
    fn deleting_asks_first() {
        let mut v = ColoursView::default();
        let mut s = settings_with(&["Autumn"]);
        v.act(Do::Ask, &mut s);
        assert_eq!(v.confirm, Some(1));
        assert_eq!(names(&s), ["Autumn"]);
        v.act(Do::Keep, &mut s);
        assert_eq!(v.confirm, None);
        assert_eq!(names(&s), ["Autumn"]);
    }

    #[test]
    fn a_full_library_takes_no_more_schemes() {
        let mut v = ColoursView::default();
        let many: Vec<String> = (0..MAX_SCHEMES).map(|i| format!("s{i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let mut s = settings_with(&refs);
        v.act(Do::New, &mut s);
        v.act(Do::Duplicate, &mut s);
        assert_eq!(s.library.schemes.len(), MAX_SCHEMES);
    }

    #[test]
    fn an_edit_is_written_clean_and_stays_valid() {
        let mut v = ColoursView::default();
        let mut s = settings_with(&["Autumn"]);
        v.follow(&s.library.schemes[0].clone());
        let d = v.draft.as_mut().unwrap();
        d.shown.name = "  ".to_owned();
        d.shown.colours.push(LibColour {
            name: " Rust\u{7} ".to_owned(),
            rgb: [183, 65, 14],
        });
        v.commit(&mut s.library);
        assert_eq!(names(&s), ["Autumn"], "a blank name keeps the old one");
        assert_eq!(s.library.schemes[0].colours[0].name, "Rust");
        let text = locus_export::library::write(&s.library);
        let (back, skipped) = locus_export::library::parse(&text).unwrap();
        assert!(skipped.is_empty());
        assert_eq!(back.schemes, s.library.schemes);
    }

    #[test]
    fn a_scheme_changed_in_the_library_replaces_the_draft() {
        let mut v = ColoursView::default();
        let mut s = settings_with(&["Autumn"]);
        v.follow(&s.library.schemes[0].clone());
        s.library.schemes[0].name = "From the other computer".to_owned();
        v.follow(&s.library.schemes[0].clone());
        assert_eq!(v.draft.unwrap().shown.name, "From the other computer");
    }

    #[test]
    fn the_pane_draws_empty_and_with_colours() {
        for colours in [0, 3] {
            let mut s = settings_with(if colours == 0 { &[] } else { &["Autumn"] });
            if let Some(scheme) = s.library.schemes.first_mut() {
                scheme.colours = vec![
                    LibColour {
                        name: String::new(),
                        rgb: [1, 2, 3],
                    };
                    colours
                ];
            }
            let before = s.library.clone();
            let mut v = ColoursView::default();
            let mut app = AppState::default();
            let ctx = egui::Context::default();
            for _ in 0..2 {
                let _ = ctx
                    .run_ui(egui::RawInput::default(), |ui| {
                        v.ui(ui, &mut app, &mut s);
                    })
                    .cleared();
            }
            assert_eq!(s.library, before, "looking changes nothing");
        }
    }

    #[test]
    fn hex_text_is_read_in_its_usual_forms() {
        assert_eq!(parse_hex("#b7410e"), Some([183, 65, 14]));
        assert_eq!(parse_hex("B7410E"), Some([183, 65, 14]));
        assert_eq!(parse_hex(" #f00 "), Some([255, 0, 0]));
        for bad in ["", "#", "#12", "#12345", "#1234567", "#gg0000", "#é00000"] {
            assert_eq!(parse_hex(bad), None, "{bad:?}");
        }
    }

    /// Typing a valid hex sets the colour; the box follows the colour when
    /// it is changed some other way (the picker), and a half-typed value
    /// leaves the colour alone.
    #[test]
    fn the_hex_box_sets_the_colour_and_follows_it() {
        let ctx = egui::Context::default();
        let mut rgb = [183, 65, 14];
        let run = |events: Vec<egui::Event>, rgb: &mut [u8; 3]| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut id = None;
            let _ = ctx
                .run_ui(input, |ui| {
                    id = Some(hex_box(ui, rgb).id);
                })
                .cleared();
            id.unwrap()
        };
        let id = run(Vec::new(), &mut rgb);
        ctx.memory_mut(|m| m.request_focus(id));
        run(Vec::new(), &mut rgb);
        let key = |k| egui::Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut erase: Vec<_> = (0..7).map(|_| key(egui::Key::Backspace)).collect();
        erase.push(egui::Event::Text("#00f".to_owned()));
        run(erase, &mut rgb);
        assert_eq!(rgb, [183, 65, 14], "a short form waits for Enter");
        run(vec![key(egui::Key::Enter)], &mut rgb);
        assert_eq!(rgb, [0, 0, 255], "a short form is a colour");
        // Enter leaves the box; back in it, typing goes on from all selected.
        ctx.memory_mut(|m| m.request_focus(id));
        run(Vec::new(), &mut rgb);
        run(Vec::new(), &mut rgb);
        run(vec![egui::Event::Text("#00f0".to_owned())], &mut rgb);
        assert_eq!(rgb, [0, 0, 255], "#00f0 is no colour: unchanged");
        run(vec![egui::Event::Text("00".to_owned())], &mut rgb);
        assert_eq!(rgb, [0, 240, 0], "#00f000");
        // The picker changes it; the box is left first.
        ctx.memory_mut(|m| m.surrender_focus(id));
        run(Vec::new(), &mut rgb);
        rgb = [1, 2, 3];
        run(Vec::new(), &mut rgb);
        ctx.memory_mut(|m| m.request_focus(id));
        run(Vec::new(), &mut rgb);
        // Focusing selects it all: End puts the cursor after the text.
        let mut edit = vec![
            key(egui::Key::End),
            key(egui::Key::Backspace),
            key(egui::Key::Backspace),
        ];
        edit.push(egui::Event::Text("ab".to_owned()));
        run(edit, &mut rgb);
        assert_eq!(rgb, [1, 2, 171], "the box showed #010203, not the old text");
    }

    /// #808: a code that is no colour changes nothing and says so once the
    /// box is left; a good one says nothing.
    #[test]
    fn a_wrong_code_says_so_and_changes_nothing() {
        for (pasted, wrong) in [("zzz", true), ("#12345", true), ("#ABC", false)] {
            let ctx = egui::Context::default();
            let mut rgb = [183, 65, 14];
            let run = |events: Vec<egui::Event>, rgb: &mut [u8; 3]| {
                let input = egui::RawInput {
                    events,
                    ..Default::default()
                };
                let mut id = None;
                let _ = ctx
                    .run_ui(input, |ui| {
                        id = Some(hex_box(ui, rgb).id);
                    })
                    .cleared();
                id.unwrap()
            };
            let id = run(Vec::new(), &mut rgb);
            ctx.memory_mut(|m| m.request_focus(id));
            run(Vec::new(), &mut rgb);
            run(Vec::new(), &mut rgb);
            run(vec![egui::Event::Paste(pasted.to_owned())], &mut rgb);
            ctx.memory_mut(|m| m.surrender_focus(id));
            run(Vec::new(), &mut rgb);
            let said = ctx
                .data(|d| d.get_temp::<bool>(id.with("bad")))
                .unwrap_or(false);
            assert_eq!(said, wrong, "{pasted:?}");
            if wrong {
                assert_eq!(rgb, [183, 65, 14], "{pasted:?} changes nothing");
            } else {
                assert_eq!(rgb, [0xaa, 0xbb, 0xcc]);
            }
        }
    }

    /// #808: a box with the keyboard, driven frame by frame.
    fn typing_rig() -> (
        egui::Context,
        impl Fn(&egui::Context, Vec<egui::Event>, &mut [u8; 3]) -> egui::Id,
    ) {
        let run = |ctx: &egui::Context, events: Vec<egui::Event>, rgb: &mut [u8; 3]| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut id = None;
            let _ = ctx
                .run_ui(input, |ui| {
                    id = Some(hex_box(ui, rgb).id);
                })
                .cleared();
            id.unwrap()
        };
        (egui::Context::default(), run)
    }

    fn esc() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// #808: three digits apply only on Enter or leaving the box, so
    /// "#ff0000" never flashes yellow on its way past "#ff0"; six apply live.
    #[test]
    fn three_digits_wait_and_six_apply_as_typed() {
        let (ctx, run) = typing_rig();
        let mut rgb = [183, 65, 14];
        let id = run(&ctx, Vec::new(), &mut rgb);
        ctx.memory_mut(|m| m.request_focus(id));
        run(&ctx, Vec::new(), &mut rgb);
        run(&ctx, Vec::new(), &mut rgb);
        run(&ctx, vec![egui::Event::Text("#ff0".into())], &mut rgb);
        assert_eq!(rgb, [183, 65, 14], "#ff0 is not yet a colour");
        run(&ctx, vec![egui::Event::Text("000".into())], &mut rgb);
        assert_eq!(rgb, [0xff, 0, 0], "#ff0000 applies as it completes");
        // A 3-digit code applies on Enter.
        ctx.memory_mut(|m| m.surrender_focus(id));
        run(&ctx, Vec::new(), &mut rgb);
        let mut rgb = [183, 65, 14];
        let id = run(&ctx, Vec::new(), &mut rgb);
        ctx.memory_mut(|m| m.request_focus(id));
        run(&ctx, Vec::new(), &mut rgb);
        run(&ctx, Vec::new(), &mut rgb);
        run(&ctx, vec![egui::Event::Text("fa0".into())], &mut rgb);
        assert_eq!(rgb, [183, 65, 14]);
        let enter = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        run(&ctx, vec![enter], &mut rgb);
        assert_eq!(rgb, [0xff, 0xaa, 0x00]);
    }

    /// #1081: a caller that doesn't keep the colour while it is typed (a
    /// preview, a value held elsewhere) doesn't lose the box its text.
    #[test]
    fn typing_the_caller_does_not_keep_stays_in_the_box() {
        let (ctx, run) = typing_rig();
        const OLD: [u8; 3] = [183, 65, 14];
        let mut rgb = OLD;
        let id = run(&ctx, Vec::new(), &mut rgb);
        ctx.memory_mut(|m| m.request_focus(id));
        run(&ctx, Vec::new(), &mut rgb);
        run(&ctx, Vec::new(), &mut rgb);
        run(&ctx, vec![egui::Event::Text("00ff00".into())], &mut rgb);
        assert_eq!(rgb, [0, 255, 0]);
        for _ in 0..3 {
            rgb = OLD;
            run(&ctx, Vec::new(), &mut rgb);
        }
        rgb = OLD;
        let enter = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        run(&ctx, vec![enter], &mut rgb);
        assert_eq!(rgb, [0, 255, 0]);
    }

    /// #808: Esc in the box puts back the colour from before typing and
    /// takes the keyboard out of the box; the key is not left for the picker
    /// (so it stays open).
    #[test]
    fn esc_in_the_hex_box_puts_the_colour_back() {
        let (ctx, run) = typing_rig();
        let mut rgb = [183, 65, 14];
        let id = run(&ctx, Vec::new(), &mut rgb);
        ctx.memory_mut(|m| m.request_focus(id));
        run(&ctx, Vec::new(), &mut rgb);
        run(&ctx, Vec::new(), &mut rgb);
        run(&ctx, vec![egui::Event::Text("00ff00".into())], &mut rgb);
        assert_eq!(rgb, [0, 255, 0], "six digits applied while typing");
        let mut left_for_picker = true;
        let _ = ctx
            .run_ui(
                egui::RawInput {
                    events: vec![esc()],
                    ..Default::default()
                },
                |ui| {
                    hex_box(ui, &mut rgb);
                    left_for_picker = ui.input(|i| i.key_pressed(egui::Key::Escape));
                },
            )
            .cleared();
        assert_eq!(rgb, [183, 65, 14], "the colour from before typing");
        assert!(!left_for_picker, "Esc is used up, the picker stays open");
        assert!(!ctx.memory(|m| m.has_focus(id)));
    }

    /// Owner, a5c: pasting a colour into the hex box did nothing. The box
    /// held a full `#rrggbb`, so the 7-character limit left no room for the
    /// paste. Focusing it now selects the text, so a paste replaces it.
    #[test]
    fn a_colour_can_be_pasted_into_the_hex_box() {
        for pasted in ["#123456", "123456", " #123456\n"] {
            let ctx = egui::Context::default();
            let mut rgb = [183, 65, 14];
            let run = |events: Vec<egui::Event>, rgb: &mut [u8; 3]| {
                let input = egui::RawInput {
                    events,
                    ..Default::default()
                };
                let mut id = None;
                let _ = ctx
                    .run_ui(input, |ui| {
                        id = Some(hex_box(ui, rgb).id);
                    })
                    .cleared();
                id.unwrap()
            };
            let id = run(Vec::new(), &mut rgb);
            ctx.memory_mut(|m| m.request_focus(id));
            run(Vec::new(), &mut rgb);
            run(Vec::new(), &mut rgb);
            run(vec![egui::Event::Paste(pasted.to_owned())], &mut rgb);
            assert_eq!(rgb, [0x12, 0x34, 0x56], "{pasted:?}");
        }
    }
}
