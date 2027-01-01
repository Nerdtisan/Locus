// SPDX-License-Identifier: AGPL-3.0-or-later
//! The app's look, from the approved M5 mockup's design tokens (#360, M5
//! design §2): chrome, panels, lines, ink, muted text and the accent, in a
//! light and a dark set. Both are installed, so View ▸ Theme (light, dark,
//! system) switches between them.
//!
//! Styling pass 2 (#384) makes the controls the mockup's, from this one
//! place: text and number fields (`.fld`: canvas fill, 1 px line border,
//! radius 4, accent border when focused), buttons (`.btn`), and three
//! shared widgets egui's style can't express: [`checkbox`] (`.ck`, filled
//! with the accent when ticked), [`segmented`] (`.seg`, a rounded, bordered
//! group, the chosen option filled) and [`swatch`] (`.swbtn`, a 22 px
//! rounded colour button). `clippy.toml` disallows egui's own check box
//! and colour button, so no panel styles its own.

use crate::settings::Units;
use egui::{
    Color32, CornerRadius, Response, RichText, Role, Sense, Stroke, StrokeKind, Theme, Ui, Visuals,
    Widget, WidgetInfo, WidgetText, pos2, vec2,
};
use locus_export::library::{LibColour, LibScheme};
use std::sync::Arc;

/// One theme's tokens, named as in the mockup's CSS.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    /// Behind the tab strip.
    pub chrome: Color32,
    /// Panes and the ribbon.
    pub panel: Color32,
    /// App bar, pane headers, status bar, hover.
    pub panel_2: Color32,
    /// Faint dividers and frames: decoration, no contrast needed.
    pub line: Color32,
    /// The edge of a control (field, button, check box, swatch, switch):
    /// 3:1 against what it sits on (WCAG 1.4.11, #642).
    pub border: Color32,
    pub ink: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_ink: Color32,
    /// Hover and selection behind ink.
    pub accent_soft: Color32,
    /// Text fields.
    pub canvas: Color32,
    /// Width of control edges and the focus ring: 1 px, 2 px in high contrast.
    pub stroke: f32,
}

/// Canvas handles (#470, M6 design §12): Bézier anchors and control
/// points, and the dots of the M5 offset and fillet handles, are drawn this
/// size (points, at every zoom) ...
pub const HANDLE_PX: f32 = 9.0;
/// ... with an outline this wide in the canvas colour, so they read over
/// fills and strokes ...
pub const HANDLE_OUTLINE_PX: f32 = 1.5;
/// ... and are grabbed within a target this wide, larger than the handle.
pub const HANDLE_HIT_PX: f32 = 16.0;

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const LIGHT: Tokens = Tokens {
    chrome: rgb(0xdfe3e9),
    panel: rgb(0xf6f7f9),
    panel_2: rgb(0xeceff3),
    line: rgb(0xc9cfd8),
    border: rgb(0x768091),
    ink: rgb(0x1b2130),
    muted: rgb(0x5a6372),
    accent: rgb(0x1c64bc),
    accent_ink: rgb(0xffffff),
    accent_soft: rgb(0xd8e6fa),
    canvas: rgb(0xfbfcfd),
    stroke: 1.0,
};

pub const DARK: Tokens = Tokens {
    chrome: rgb(0x23272f),
    panel: rgb(0x2a2f38),
    panel_2: rgb(0x323844),
    line: rgb(0x3e4552),
    border: rgb(0x858c99),
    ink: rgb(0xe3e7ee),
    muted: rgb(0x9aa3b3),
    accent: rgb(0x70a9f0),
    accent_ink: rgb(0x0d1420),
    accent_soft: rgb(0x233a5a),
    canvas: rgb(0x1c2027),
    stroke: 1.0,
};

/// High contrast (#642 stage 4): text 7:1 (WCAG 1.4.6), control edges and the
/// focus ring 4.5:1 and 2 px wide, on every surface. Light and dark variants
/// so the system's light/dark choice still applies.
pub const HC_LIGHT: Tokens = Tokens {
    chrome: rgb(0xffffff),
    panel: rgb(0xffffff),
    panel_2: rgb(0xf0f0f0),
    line: rgb(0x595959),
    border: rgb(0x202020),
    ink: rgb(0x000000),
    muted: rgb(0x333333),
    accent: rgb(0x0030a0),
    accent_ink: rgb(0xffffff),
    accent_soft: rgb(0xd6e2ff),
    canvas: rgb(0xffffff),
    stroke: 2.0,
};

pub const HC_DARK: Tokens = Tokens {
    chrome: rgb(0x000000),
    panel: rgb(0x000000),
    panel_2: rgb(0x1a1a1a),
    line: rgb(0xbfbfbf),
    border: rgb(0xe0e0e0),
    ink: rgb(0xffffff),
    muted: rgb(0xd0d0d0),
    accent: rgb(0x8cc0ff),
    accent_ink: rgb(0x000000),
    accent_soft: rgb(0x001c4d),
    canvas: rgb(0x000000),
    stroke: 2.0,
};

/// Is high contrast on for this window? Kept in the egui context, so tests
/// and windows stay independent.
fn contrast_id() -> egui::Id {
    egui::Id::unique("locus_high_contrast")
}

/// Is high contrast on in this window (#642)?
pub fn high_contrast(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(contrast_id()))
        .unwrap_or(false)
}

/// The tokens of the theme `ui` is drawn in.
pub fn tokens(ui: &egui::Ui) -> Tokens {
    let high = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(contrast_id()))
        .unwrap_or(false);
    match (high, ui.visuals().dark_mode) {
        (false, false) => LIGHT,
        (false, true) => DARK,
        (true, false) => HC_LIGHT,
        (true, true) => HC_DARK,
    }
}

/// egui visuals from a token set.
pub fn visuals(t: &Tokens, dark: bool) -> Visuals {
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.override_text_color = None;
    v.panel_fill = t.panel;
    v.window_fill = t.panel;
    v.window_stroke = Stroke::new(1.0, t.line);
    v.faint_bg_color = t.panel_2;
    v.extreme_bg_color = t.canvas;
    v.code.bg_color = t.panel_2;
    v.hyperlink_color = t.accent;
    v.weak_text_color = Some(t.muted);
    v.selection.bg_fill = t.accent_soft;
    v.selection.stroke = Stroke::new(t.stroke, t.accent);
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(6);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = t.panel;
    w.noninteractive.weak_bg_fill = t.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, t.line);
    w.noninteractive.fg_stroke = Stroke::new(1.0, t.ink);
    // Fields and buttons as the mockup's `.fld` / `.btn` (#384): the canvas
    // colour inside a 1 px line border. Icon buttons (`.ib`, `.tb`) stay
    // frameless until hovered, as egui's selectable buttons are; hover and
    // active take the soft accent.
    w.inactive.bg_fill = t.canvas;
    w.inactive.weak_bg_fill = t.canvas;
    w.inactive.bg_stroke = Stroke::new(t.stroke, t.border);
    w.inactive.fg_stroke = Stroke::new(1.0, t.ink);
    w.hovered.bg_fill = t.canvas;
    w.hovered.weak_bg_fill = t.accent_soft;
    w.hovered.bg_stroke = Stroke::new(t.stroke, t.border);
    w.hovered.fg_stroke = Stroke::new(1.5, t.ink);
    w.active.bg_fill = t.accent_soft;
    w.active.weak_bg_fill = t.accent_soft;
    w.active.bg_stroke = Stroke::new(t.stroke, t.accent);
    w.active.fg_stroke = Stroke::new(1.5, t.accent);
    w.open.bg_fill = t.accent_soft;
    w.open.weak_bg_fill = t.accent_soft;
    w.open.bg_stroke = Stroke::new(t.stroke, t.border);
    w.open.fg_stroke = Stroke::new(1.0, t.ink);
    for s in [
        &mut w.noninteractive,
        &mut w.inactive,
        &mut w.hovered,
        &mut w.active,
        &mut w.open,
    ] {
        s.corner_radius = CornerRadius::same(FIELD_RADIUS);
        // No grow-on-hover: fields keep their size, as in the mockup.
        s.expansion = 0.0;
    }
    v.text_edit_bg_color = Some(t.canvas);
    v
}

/// `.fld` / `.btn` corner radius.
const FIELD_RADIUS: u8 = 4;
/// `.seg` corner radius.
const SEG_RADIUS: u8 = 5;
/// `.ck` box: 13 px, radius 3.
const CHECK_SIZE: f32 = 13.0;
const CHECK_RADIUS: u8 = 3;
/// `.swbtn`: 22 px, radius 4.
const SWATCH: f32 = 22.0;

/// The mockup's control sizes (#384): 22 px fields and rows (`.fld`
/// height), 6 px horizontal padding, 13 px check boxes.
pub fn spacing(s: &mut egui::style::Spacing) {
    s.interact_size.y = 22.0;
    s.button_padding = vec2(6.0, 3.0);
    s.icon_width = CHECK_SIZE;
    s.icon_width_inner = 7.0;
    s.icon_spacing = 6.0;
}

/// Install both token sets as egui's light and dark visuals, with the
/// mockup's control sizes.
pub fn install(ctx: &egui::Context) {
    for (theme, t, dark) in [(Theme::Light, &LIGHT, false), (Theme::Dark, &DARK, true)] {
        ctx.style_mut_of(theme, |s| {
            s.visuals = visuals(t, dark);
            spacing(&mut s.spacing);
        });
    }
    // Last in every pass of every window, so it lies on top (#847).
    // Read before the widgets take the keys out of the input.
    ctx.on_begin_pass(
        "focus-input",
        std::sync::Arc::new(|ui: &mut Ui| note_input(ui.ctx())),
    );
    ctx.on_end_pass(
        "focus-ring",
        std::sync::Arc::new(|ui: &mut Ui| focus_ring(ui.ctx())),
    );
}

/// Width of the keyboard focus ring, in every theme (#847).
pub(crate) const FOCUS_RING: f32 = 2.0;

/// Panel colour left between a control and its ring (#847). Without it the
/// ring round a filled control (a blue button, a chosen tool or row) is the
/// same colour as the fill, and the control only looks a little bigger.
pub(crate) const FOCUS_GAP: f32 = 2.0;

/// Panel colour outside the ring, so that a neighbour's edge or fill never
/// runs into it.
const FOCUS_EDGE: f32 = 1.0;

/// How far the ring, with the panel colour round it, reaches past a control.
pub(crate) const FOCUS_REACH: f32 = FOCUS_GAP + FOCUS_RING + FOCUS_EDGE;

/// Which side of a control's edge the ring goes.
#[derive(Clone, Copy)]
pub(crate) enum RingSide {
    /// Round the control.
    Outside,
    /// Within it, for a row in a list, which has no room round it.
    Inside,
}

/// The one way a focus ring is drawn: the ring, and the gap between it and
/// the control.
pub(crate) fn paint_ring(painter: &egui::Painter, rect: egui::Rect, side: RingSide) {
    let visuals = &painter.ctx().global_style().visuals;
    let ring = Stroke::new(FOCUS_RING, visuals.selection.stroke.color);
    let gap = Stroke::new(FOCUS_GAP, visuals.panel_fill);
    match side {
        RingSide::Outside => {
            painter.rect_stroke(rect, FIELD_RADIUS, gap, StrokeKind::Outside);
            painter.rect_stroke(
                rect.expand(FOCUS_GAP),
                FIELD_RADIUS + FOCUS_GAP as u8,
                ring,
                StrokeKind::Outside,
            );
            painter.rect_stroke(
                rect.expand(FOCUS_GAP + FOCUS_RING),
                FIELD_RADIUS + (FOCUS_GAP + FOCUS_RING) as u8,
                Stroke::new(FOCUS_EDGE, visuals.panel_fill),
                StrokeKind::Outside,
            );
        }
        RingSide::Inside => {
            painter.rect_stroke(rect, FIELD_RADIUS, ring, StrokeKind::Inside);
            // Thinner within, or it would cover the row's words.
            painter.rect_stroke(
                rect.shrink(FOCUS_RING),
                FIELD_RADIUS - FOCUS_RING as u8,
                Stroke::new(1.0, visuals.panel_fill),
                StrokeKind::Inside,
            );
        }
    }
}

fn no_ring_key(id: egui::Id) -> egui::Id {
    id.with("locus-no-focus-ring")
}

/// This widget draws its own focus mark: the drawing area (its pane's
/// outline) and the Objects list. No second one.
pub(crate) fn no_focus_ring(ctx: &egui::Context, id: egui::Id) {
    ctx.data_mut(|d| d.insert_temp(no_ring_key(id), true));
}

fn keyboard_key() -> egui::Id {
    egui::Id::unique("locus-focus-by-keyboard")
}

/// Is the person getting about by keyboard? Focus marks show only then
/// (#847): a click gives a text box or a dialog's button the focus too.
pub(crate) fn by_keyboard(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(keyboard_key()))
        .unwrap_or(false)
}

fn had_focus_key(ctx: &egui::Context) -> egui::Id {
    keyboard_key().with(("had", ctx.viewport_id()))
}

/// Whichever came last: a key that moves about or presses, or a press of the
/// mouse or a finger. Typing and other shortcuts change nothing. A screen
/// reader presses and moves without either, so its requests count as keys
/// (#843), unless they ask for the focus to be where it already was.
fn note_input(ctx: &egui::Context) {
    use egui::accesskit::Action;
    use egui::{Event, Key};
    let key = had_focus_key(ctx);
    let had = ctx.data(|d| d.get_temp::<Option<egui::Id>>(key));
    let had = had.flatten().map(|id| id.accesskit_id());
    let now = ctx.input(|i| {
        i.events.iter().rev().find_map(|e| match e {
            Event::PointerButton { pressed: true, .. } => Some(false),
            Event::AccessKitActionRequest(r) => match r.action {
                Action::Click => Some(true),
                Action::Focus => (had != Some(r.target_node)).then_some(true),
                _ => None,
            },
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => (matches!(
                key,
                Key::Tab
                    | Key::ArrowUp
                    | Key::ArrowDown
                    | Key::ArrowLeft
                    | Key::ArrowRight
                    | Key::Home
                    | Key::End
                    | Key::PageUp
                    | Key::PageDown
                    | Key::Enter
                    | Key::Space
                    | Key::Escape
                    | Key::F6
                    | Key::F10
            ) || (*key == Key::L && modifiers.command && modifiers.shift))
                .then_some(true),
            _ => None,
        })
    });
    let before = previous_key(ctx);
    ctx.data_mut(|d| {
        let was = d.get_temp::<bool>(keyboard_key()).unwrap_or(false);
        d.insert_temp(before, was);
        if let Some(keys) = now {
            d.insert_temp(keyboard_key(), keys);
        }
    });
}

fn previous_key(ctx: &egui::Context) -> egui::Id {
    keyboard_key().with(ctx.viewport_id())
}

/// A shortcut that moves the keyboard somewhere new was pressed (#854).
pub(crate) fn key_used(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(keyboard_key(), true));
}

/// This pass's presses reached nothing (a question opened over them, #844):
/// they don't count as the last thing used either.
pub(crate) fn input_dropped(ctx: &egui::Context) {
    let before = previous_key(ctx);
    ctx.data_mut(|d| {
        if let Some(was) = d.get_temp::<bool>(before) {
            d.insert_temp(keyboard_key(), was);
        }
    });
}

/// Is this the window in use? A window keeps its own focused widget while
/// another has the keyboard; only one of them may show a mark.
pub(crate) fn window_in_use(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.focused)
}

/// One ring round whatever has the keyboard focus (#847). Many of egui's
/// widgets and of ours paint nothing, or only a faint tint, when focused.
fn focus_ring(ctx: &egui::Context) {
    // For the next pass: egui moves the focus before anything can ask.
    let has = ctx.memory(|m| m.focused());
    let key = had_focus_key(ctx);
    ctx.data_mut(|d| d.insert_temp(key, has));
    if !by_keyboard(ctx) || !window_in_use(ctx) {
        return;
    }
    let Some(id) = ctx.memory(|m| m.focused()) else {
        return;
    };
    if ctx.data(|d| d.get_temp::<bool>(no_ring_key(id))) == Some(true) {
        return;
    }
    let Some(r) = ctx.read_response(id) else {
        return;
    };
    // A pane's own stop is a dot: the pane draws its outline. Nothing is
    // drawn for a widget that is scrolled out of sight.
    if r.rect.width() <= 2.0 || !r.interact_rect.is_positive() {
        return;
    }
    let painter = ctx
        .layer_painter(r.layer_id)
        .with_clip_rect(r.interact_rect.expand(FOCUS_REACH + 1.0));
    paint_ring(&painter, r.rect, RingSide::Outside);
}

/// The contents of a scroll area, which scrolls to the widget that the
/// keyboard has just moved to (#847).
pub(crate) fn follow_focus_in<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let drawn = |ui: &Ui, id: egui::Id| ui.ctx().viewport(|v| v.this_pass.widgets.contains(id));
    let focused = ui.memory(|m| m.focused());
    let before = focused.is_some_and(|id| drawn(ui, id));
    let out = add(ui);
    let key = ui.scope_id().with("follow-focus");
    let seen = ui.data(|d| d.get_temp::<Option<egui::Id>>(key)).flatten();
    if seen == focused {
        return out;
    }
    ui.data_mut(|d| d.insert_temp(key, focused));
    // Not a click: what was clicked is already where the pointer is.
    if before || ui.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
        return out;
    }
    if let Some(id) = focused.filter(|id| drawn(ui, *id))
        && let Some(r) = ui.ctx().read_response(id)
        && r.rect.width() > 2.0
    {
        ui.scroll_to_rect(r.rect.expand(FOCUS_REACH + 2.0), None);
        ui.ctx().request_repaint();
    }
    out
}

/// Switch between the normal and the high-contrast token sets (#642 stage 4):
/// refills egui's two style slots and remembers the choice for [`tokens`].
pub fn set_high_contrast(ctx: &egui::Context, high: bool) {
    ctx.data_mut(|d| d.insert_temp(contrast_id(), high));
    let sets = if high {
        [
            (Theme::Light, &HC_LIGHT, false),
            (Theme::Dark, &HC_DARK, true),
        ]
    } else {
        [(Theme::Light, &LIGHT, false), (Theme::Dark, &DARK, true)]
    };
    for (theme, t, dark) in sets {
        ctx.style_mut_of(theme, |s| s.visuals = visuals(t, dark));
    }
}

/// Does the system ask for more contrast? The browser says so
/// (`prefers-contrast: more`); desktop does not read the OS yet (#782).
#[must_use]
pub fn system_wants_contrast() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|w| w.match_media("(prefers-contrast: more)").ok().flatten())
            .is_some_and(|m| m.matches())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        false
    }
}

/// Turn the window's own motion off or on (#642 stage 4, WCAG 2.3.3): the
/// time egui eases menus, panels, hover fades and check ticks over, and its
/// scroll-to easing. Locus draws no motion of its own, so this is all of it.
pub fn set_reduced_motion(ctx: &egui::Context, reduced: bool) {
    let normal = egui::Style::default();
    for theme in [Theme::Light, Theme::Dark] {
        ctx.style_mut_of(theme, |s| {
            if reduced {
                s.animation_time = 0.0;
                s.scroll_animation = egui::style::ScrollAnimation::none();
            } else {
                s.animation_time = normal.animation_time;
                s.scroll_animation = normal.scroll_animation;
            }
        });
    }
}

/// What the system asks for. The browser says so (`prefers-reduced-motion`);
/// on desktop it is not read yet: Rust here forbids `unsafe`, which Windows'
/// own query needs, so desktop follows the setting only.
#[must_use]
pub fn system_reduces_motion() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|w| {
                w.match_media("(prefers-reduced-motion: reduce)")
                    .ok()
                    .flatten()
            })
            .is_some_and(|m| m.matches())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        false
    }
}

/// The mockup's check box (`.ck`, #384): a 13 px rounded box in the canvas
/// colour with a line border; ticked, it fills with the accent and the tick
/// is drawn in the accent's ink. `mixed` draws a dash (a mixed selection).
pub struct Checkbox<'a> {
    checked: &'a mut bool,
    text: WidgetText,
    mixed: bool,
}

impl<'a> Checkbox<'a> {
    pub fn new(checked: &'a mut bool, text: impl Into<WidgetText>) -> Self {
        Self {
            checked,
            text: text.into(),
            mixed: false,
        }
    }

    pub fn mixed(mut self, mixed: bool) -> Self {
        self.mixed = mixed;
        self
    }
}

impl Widget for Checkbox<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let Checkbox {
            checked,
            text,
            mixed,
        } = self;
        let gap = ui.spacing().icon_spacing;
        let wrap = ui.available_width() - CHECK_SIZE - gap;
        let galley =
            (!text.is_empty()).then(|| text.into_galley(ui, None, wrap, egui::TextStyle::Button));
        let text_w = galley.as_ref().map_or(0.0, |g| gap + g.size().x);
        let h = galley
            .as_ref()
            .map_or(0.0, |g| g.size().y)
            .max(ui.spacing().interact_size.y);
        let (rect, mut resp) = ui.allocate_exact_size(vec2(CHECK_SIZE + text_w, h), Sense::click());
        if resp.clicked() {
            *checked = !*checked;
            resp.mark_changed();
        }
        let label = galley
            .as_ref()
            .map_or_else(String::new, |g| g.text().to_owned());
        resp.widget_info(|| {
            WidgetInfo::selected(Role::CheckBox, ui.is_enabled(), *checked, &label)
        });
        if ui.is_rect_visible(rect) {
            let t = tokens(ui);
            let on = *checked || mixed;
            let b = egui::Rect::from_center_size(
                pos2(rect.left() + CHECK_SIZE / 2.0, rect.center().y),
                vec2(CHECK_SIZE, CHECK_SIZE),
            );
            let (fill, edge) = if on {
                (t.accent, t.accent)
            } else if resp.hovered() {
                (t.canvas, t.accent)
            } else {
                (t.canvas, t.border)
            };
            let p = ui.painter();
            p.rect(
                b,
                CHECK_RADIUS,
                fill,
                Stroke::new(t.stroke, edge),
                StrokeKind::Inside,
            );
            let ink = Stroke::new(1.6, t.accent_ink);
            let at = |x: f32, y: f32| pos2(b.left() + x * b.width(), b.top() + y * b.height());
            if mixed {
                p.line_segment([at(0.27, 0.5), at(0.73, 0.5)], ink);
            } else if *checked {
                p.add(egui::Shape::line(
                    vec![at(0.24, 0.52), at(0.43, 0.7), at(0.77, 0.32)],
                    ink,
                ));
            }
            if let Some(g) = galley {
                let color = ui.style().interact(&resp).text_color();
                let top = rect.center().y - g.size().y / 2.0;
                p.galley(pos2(b.right() + gap, top), g, color);
            }
        }
        resp
    }
}

/// The label column of a form row (`.row .lb{flex:0 0 92px}`).
const LABEL_W: f32 = 92.0;

/// One row of a form: a muted label in the label column, then `add`. It
/// wraps, and where the field would have less room than the label column
/// the label goes above it, so a narrow pane never cuts it off (#517).
pub fn form_row<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    // What shows of the pane: a wider row above may have stretched it.
    let width = (ui.clip_rect().right() - ui.cursor().left()).min(ui.available_width());
    let shown = ui.scope(|ui| {
        ui.set_max_width(width.max(60.0));
        if width < 2.0 * LABEL_W {
            ui.weak(label);
            return ui.horizontal_wrapped(add).inner;
        }
        let row = ui.horizontal_wrapped(|ui| {
            let size = vec2(LABEL_W, ui.spacing().interact_size.y);
            let layout = egui::Layout::left_to_right(egui::Align::Center);
            ui.allocate_ui_with_layout(size, layout, |ui| {
                ui.set_min_width(LABEL_W);
                ui.weak(label);
            });
            add(ui)
        });
        row.inner
    });
    shown.inner
}

/// A row whose controls move to the next line whole, never squeezed (#892).
/// Inside it, disable a control with `add_enabled`: what `add_enabled_ui`
/// makes is one block that can't wrap.
pub fn whole_controls<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    ui.horizontal_wrapped(|ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        add(ui)
    })
}

/// Sets the display unit every length field shows (#517). The app does this
/// each frame, for every window.
pub fn set_units(ctx: &egui::Context, units: Units) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("locus-units"), units));
}

/// The display unit; mm until the app says otherwise.
pub fn units(ui: &Ui) -> Units {
    ui.data(|d| d.get_temp(egui::Id::unique("locus-units")))
        .unwrap_or_default()
}

/// A number field whose value is a length in millimetres.
pub trait LengthField: Sized {
    /// Shows and reads it in `units`. The value, range and speed stay in
    /// millimetres.
    #[must_use]
    fn length(self, units: Units) -> Self;

    /// [`LengthField::length`] when `suffix` says it is a length, else that
    /// suffix: for helpers told each field's unit as text.
    #[must_use]
    fn unit(self, suffix: &str, units: Units) -> Self;
}

impl LengthField for egui::DragValue<'_> {
    fn length(self, units: Units) -> Self {
        let field = self.suffix(format!(" {}", units.label()));
        if units == Units::Mm {
            return field;
        }
        field
            .custom_formatter(|mm, decimals| {
                let most = *decimals.end() + 1;
                egui::emath::format_with_decimals_in_range(mm / 25.4, *decimals.start()..=most)
            })
            .custom_parser(|text| text.trim().parse::<f64>().ok().map(|v| v * 25.4))
    }

    fn unit(self, suffix: &str, units: Units) -> Self {
        if suffix == " mm" {
            self.length(units)
        } else {
            self.suffix(suffix)
        }
    }
}

/// A length held in millimetres, dragged and typed in the display unit
/// (#517). `range` and `speed` are in millimetres.
pub fn length(
    ui: &mut Ui,
    mm: &mut f64,
    units: Units,
    range: std::ops::RangeInclusive<f64>,
    speed: f64,
) -> Response {
    ui.add(
        egui::DragValue::new(mm)
            .range(range)
            .speed(speed)
            .max_decimals(3)
            .length(units),
    )
}

/// A number field's edit: the value while it is dragged, then the value to
/// commit, once, when it is let go or typed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edit {
    Live(f64),
    Done(f64),
}

/// A number that can be dragged or typed (#560), for values whose commit is
/// one undo step: a drag reports [`Edit::Live`] as it goes and one
/// [`Edit::Done`] on release. `salt` tells fields of one parent apart.
pub fn number(
    ui: &mut Ui,
    salt: &str,
    value: f64,
    enabled: bool,
    build: impl FnOnce(egui::DragValue<'_>) -> egui::DragValue<'_>,
) -> (Response, Option<Edit>) {
    let id = ui.scope_id().with(("number", salt));
    let held: Option<f64> = ui.data(|d| d.get_temp(id));
    let mut v = held.unwrap_or(value);
    let field = build(egui::DragValue::new(&mut v).update_while_editing(false));
    let r = ui.add_enabled(enabled, field);
    let held = if r.changed() { Some(v) } else { held };
    let edit = match held {
        Some(v) if r.dragged() => {
            ui.data_mut(|d| d.insert_temp(id, v));
            Some(Edit::Live(v))
        }
        Some(v) => {
            ui.data_mut(|d| d.remove::<f64>(id));
            Some(Edit::Done(v))
        }
        None => None,
    };
    (r, edit)
}

/// How far a drag over an expression field goes (#588).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragStep {
    /// Change per point dragged, and what the value snaps to.
    pub per_pt: f64,
    pub snap: f64,
    /// Both are this much finer with Shift (1 for whole numbers).
    pub fine: f64,
    pub min: f64,
    pub max: f64,
}

impl DragStep {
    /// A count of at least `min`.
    #[must_use]
    pub const fn count(min: f64) -> Self {
        Self {
            per_pt: 0.1,
            snap: 1.0,
            fine: 1.0,
            min,
            max: 1000.0,
        }
    }

    /// Whole degrees; tenths with Shift.
    #[must_use]
    pub const fn degrees() -> Self {
        Self {
            per_pt: 0.5,
            snap: 1.0,
            fine: 0.1,
            min: -360.0,
            max: 360.0,
        }
    }

    /// A length shown in `units`, or a plain number.
    #[must_use]
    pub fn length(units: crate::settings::Units, min: f64) -> Self {
        let snap = match units {
            crate::settings::Units::Inch => 0.01,
            _ => 0.1,
        };
        Self {
            per_pt: snap,
            snap,
            fine: 0.1,
            min,
            max: 1e6,
        }
    }
}

/// `text` as a plain number; `None` for an expression.
fn plain(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Let a drag across the expression field `r` change the plain number in it
/// (#588); a click still types, and an expression is never overwritten.
/// `Live` while it goes, one `Done` when it is let go.
pub fn drag_text(ui: &Ui, r: &Response, text: &mut String, step: DragStep) -> Option<Edit> {
    if r.has_focus() || !r.enabled() {
        return None;
    }
    let id = r.id.with("drag");
    let over = ui.interact(r.rect, id, Sense::click_and_drag());
    if over.clicked() {
        r.request_focus();
        let mut state = egui::TextEdit::load_state(ui.ctx(), r.id).unwrap_or_default();
        let all = egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        );
        state.cursor.set_char_range(Some(all));
        state.store(ui.ctx(), r.id);
        return None;
    }
    if plain(text).is_some() {
        over.clone()
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
            .on_hover_text(
                "Drag to change it (Shift for finer), or click to type a number or an expression",
            );
    } else {
        over.clone()
            .on_hover_text("An expression: click to edit it");
    }
    if over.drag_started() {
        ui.data_mut(|d| match plain(text) {
            Some(v) => {
                d.insert_temp(id, v);
            }
            None => d.remove::<f64>(id),
        });
    }
    // The exact value under the drag; none for an expression.
    let at: f64 = ui.data(|d| d.get_temp(id))?;
    if over.drag_stopped() {
        ui.data_mut(|d| d.remove::<f64>(id));
        return plain(text).map(Edit::Done);
    }
    let dx = f64::from(over.drag_delta().x);
    if !over.dragged() || dx == 0.0 {
        return None;
    }
    let fine = if ui.input(|i| i.modifiers.shift) {
        step.fine
    } else {
        1.0
    };
    let at = (at + dx * step.per_pt * fine).clamp(step.min, step.max);
    ui.data_mut(|d| d.insert_temp(id, at));
    let snap = step.snap * fine;
    let v = ((at / snap).round() * snap).clamp(step.min, step.max);
    let mut t = format!("{v:.4}");
    if t.contains('.') {
        t.truncate(t.trim_end_matches('0').trim_end_matches('.').len());
    }
    if t == "-0" {
        "0".clone_into(&mut t);
    }
    *text = t;
    Some(Edit::Live(v))
}

/// `ui.add(Checkbox::new(checked, text))`: the app's only check box.
pub fn checkbox(ui: &mut Ui, checked: &mut bool, text: impl Into<WidgetText>) -> Response {
    ui.add(Checkbox::new(checked, text))
}

/// The mockup's segmented switch (`.seg`, #384): one button per option in
/// a rounded group with a line border and dividers, the chosen one filled
/// with the accent. Returns the option clicked, if it differs from
/// `current`.
pub fn segmented<T: Copy + PartialEq>(ui: &mut Ui, current: T, options: &[(T, &str)]) -> Option<T> {
    segmented_clicked(ui, current, options).filter(|v| *v != current)
}

/// [`segmented`], for a control where clicking what is already chosen means
/// something too (#980).
pub fn segmented_clicked<T: Copy + PartialEq>(
    ui: &mut Ui,
    current: T,
    options: &[(T, &str)],
) -> Option<T> {
    let t = tokens(ui);
    let mut picked = None;
    let n = options.len();
    // Wraps, so a narrow pane never cuts an option off (#517).
    let group = ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 1.0);
        // A choice that doesn't fit goes to the next line whole (#878).
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        let mut rects = Vec::with_capacity(n);
        for (i, &(v, label)) in options.iter().enumerate() {
            let on = v == current;
            let text = RichText::new(label).size(11.0);
            let text = if on { text.color(t.accent_ink) } else { text };
            let r = SEG_RADIUS - 1;
            let corner = CornerRadius {
                nw: if i == 0 { r } else { 0 },
                sw: if i == 0 { r } else { 0 },
                ne: if i + 1 == n { r } else { 0 },
                se: if i + 1 == n { r } else { 0 },
            };
            let b = egui::Button::new(text)
                .fill(if on { t.accent } else { t.canvas })
                .stroke(Stroke::NONE)
                .corner_radius(corner)
                .min_size(vec2(0.0, 20.0));
            let resp = ui.add(b);
            if resp.clicked() {
                picked = Some(v);
            }
            rects.push(resp.rect);
        }
        rects
    });
    let p = ui.painter();
    let line = Stroke::new(t.stroke, t.border);
    // One outline and its dividers a line.
    for one in group.inner.chunk_by(|a, b| (a.top() - b.top()).abs() < 1.0) {
        for r in one.iter().skip(1) {
            p.vline(r.left(), r.y_range(), line);
        }
        if let (Some(first), Some(last)) = (one.first(), one.last()) {
            p.rect_stroke(first.union(*last), SEG_RADIUS, line, StrokeKind::Inside);
        }
    }
    picked
}

/// The mockup's colour button (`.swbtn`, #384): a 22 px swatch, radius 4,
/// with a line border; a click opens egui's colour picker.
pub fn swatch(ui: &mut Ui, srgb: &mut [u8; 3]) -> Response {
    swatch_sized(ui, srgb, SWATCH)
}

/// One cell of a [`preset_grid`].
pub struct PresetCell<'a> {
    pub name: &'a str,
    /// What it is or does, on hover.
    pub tip: String,
    pub selected: bool,
}

/// What a click on a preset grid's cell was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// Use it.
    Pick(usize),
    /// A right-click: more about it.
    More(usize),
}

/// A preset cell's size: a picture over its name (#517).
pub const PRESET_CELL: egui::Vec2 = vec2(76.0, 42.0);

/// A palette of presets, each a picture over its name; it wraps at the
/// pane's width, so it never runs off the edge. `paint` draws cell `i`'s
/// picture in the rectangle it is given. A click returns the cell's index,
/// and a right-click says so, for the caller to show what else can be done
/// with it (not a menu: one inside a popup would close it). The look of every
/// list of presets: gradients, dashes, strokes (#517).
pub fn preset_grid(
    ui: &mut Ui,
    cells: &[PresetCell<'_>],
    paint: &dyn Fn(&egui::Painter, egui::Rect, usize),
) -> Option<Click> {
    let t = tokens(ui);
    let mut clicked: Option<Click> = None;
    // What shows of the pane: a form grid doesn't limit its cells, so the
    // grid fits itself, with room for one cell at least.
    let width = (ui.clip_rect().right() - ui.cursor().left()).min(ui.available_width());
    ui.scope(|ui| {
        ui.set_max_width(width.max(PRESET_CELL.x));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            for (i, cell) in cells.iter().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(PRESET_CELL, egui::Sense::click());
                let painter = ui.painter();
                let hot = resp.hovered() || resp.has_focus();
                let fill = if hot { t.panel_2 } else { t.canvas };
                painter.rect_filled(rect, FIELD_RADIUS, fill);
                let stroke = if cell.selected {
                    Stroke::new(t.stroke * 1.5, t.accent)
                } else {
                    Stroke::new(t.stroke, t.border)
                };
                painter.rect_stroke(rect, FIELD_RADIUS, stroke, StrokeKind::Inside);
                let picture = egui::Rect::from_min_max(
                    rect.min + vec2(4.0, 4.0),
                    egui::pos2(rect.right() - 4.0, rect.top() + 26.0),
                );
                paint(painter, picture, i);
                // One line, cut with an ellipsis where it doesn't fit.
                let mut job = egui::text::LayoutJob::simple_singleline(
                    cell.name.to_owned(),
                    egui::FontId::proportional(10.5),
                    if cell.selected { t.ink } else { t.muted },
                );
                job.wrap.max_width = rect.width() - 8.0;
                job.wrap.max_rows = 1;
                job.wrap.break_anywhere = true;
                let galley = painter.layout_job(job);
                let at = egui::pos2(rect.center().x - galley.size().x / 2.0, rect.top() + 28.0);
                painter.galley(at, galley, t.ink);
                resp.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::RadioButton,
                        true,
                        cell.selected,
                        cell.name,
                    )
                });
                let resp = named(resp.on_hover_text(&cell.tip), cell.name);
                if resp.clicked() {
                    clicked = Some(Click::Pick(i));
                } else if resp.secondary_clicked() {
                    clicked = Some(Click::More(i));
                }
            }
        });
    });
    clicked
}

/// Space kept between a dropdown and the window's edge, frame included.
const MENU_MARGIN: f32 = 16.0;

/// How tall a dropdown may be (#767): the room on the roomier side of the
/// button it hangs from, or the whole window for a submenu or a context
/// menu, which egui moves to fit.
pub fn menu_room(ctx: &egui::Context, anchor: Option<egui::Rect>) -> f32 {
    let screen = ctx.content_rect();
    let room = anchor.map_or(screen.height(), |a| {
        (a.top() - screen.top()).max(screen.bottom() - a.bottom())
    });
    (room - MENU_MARGIN).max(48.0)
}

/// A dropdown's entries, scrolling once they are taller than `room`. Every
/// menu and popup list goes through here (#767).
pub fn menu_body<R>(ui: &mut Ui, room: f32, content: impl FnOnce(&mut Ui) -> R) -> R {
    egui::ScrollArea::vertical()
        .max_height(room)
        // Or egui offers only the room on the side it opened on last frame,
        // and never turns the list upward.
        .min_scrolled_height(room)
        .show(ui, |ui| {
            let r = content(ui);
            tab_into(ui);
            follow_focus(ui);
            r
        })
        .inner
}

/// Scroll an entry that has just taken the keyboard focus into sight.
fn follow_focus(ui: &Ui) {
    let focused = ui.memory(|m| m.focused());
    let key = ui.scope_id().with("menu-focus");
    if ui.data(|d| d.get_temp::<Option<egui::Id>>(key)) == Some(focused) {
        return;
    }
    ui.data_mut(|d| d.insert_temp(key, focused));
    if let Some(r) = focused.and_then(|id| ui.ctx().read_response(id))
        && r.layer_id == ui.layer_id()
    {
        ui.scroll_to_rect(r.rect.expand(FOCUS_REACH), None);
    }
}

/// `ui.menu_button`, with entries that scroll in a small window.
pub fn menu_button<'a, R>(
    ui: &mut Ui,
    atoms: impl egui::IntoAtoms<'a>,
    content: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    let anchor = (!egui::containers::menu::is_in_menu(ui)).then(|| {
        let top = ui.cursor().top();
        egui::Rect::from_x_y_ranges(
            ui.cursor().x_range(),
            top..=top + ui.spacing().interact_size.y,
        )
    });
    let room = menu_room(ui.ctx(), anchor);
    #[allow(clippy::disallowed_methods)] // wrapped here, once
    ui.menu_button(atoms, |ui| menu_body(ui, room, content))
}

/// `response.context_menu`, with entries that scroll in a small window.
pub fn context_menu(resp: &Response, content: impl FnOnce(&mut Ui)) {
    let room = menu_room(&resp.ctx, None);
    #[allow(clippy::disallowed_methods)] // wrapped here, once
    resp.context_menu(|ui| menu_body(ui, room, content));
}

/// A combo box whose list fits the window (#767). egui's own list scrolls,
/// but at a fixed height.
pub trait FitsWindow {
    fn fits(self, ui: &Ui) -> Self;
}

impl FitsWindow for egui::ComboBox<'_> {
    fn fits(self, ui: &Ui) -> Self {
        let top = ui.cursor().top();
        let anchor = egui::Rect::from_x_y_ranges(
            ui.cursor().x_range(),
            top..=top + ui.spacing().interact_size.y,
        );
        let room = menu_room(ui.ctx(), Some(anchor));
        self.height(room.min(ui.spacing().combo_height))
    }
}

/// A list one thing is picked from. egui shuts it on a pointer click only:
/// a pick with a key or a screen reader shuts it too, and the keyboard goes
/// back to the list's button (#854). A list for several picks uses
/// `show_ui` itself.
pub fn pick_one<R>(
    combo: egui::ComboBox,
    ui: &mut Ui,
    content: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    let mut picked = false;
    #[allow(clippy::disallowed_methods)] // wrapped here, once
    let shown = combo.show_ui(ui, |ui| {
        let r = content(ui);
        tab_into(ui);
        follow_focus(ui);
        let asked = ui.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::AccessKitActionRequest(a)
                        if a.action == egui::accesskit::Action::Click =>
                    {
                        Some(a.target_node)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        let focused = ui.memory(|m| m.focused());
        let layer = ui.layer_id();
        picked = !ui.input(|i| i.pointer.any_click())
            && ui
                .ctx()
                .viewport(|v| {
                    v.this_pass
                        .widgets
                        .get_layer(layer)
                        .map(|w| w.id)
                        .collect::<Vec<_>>()
                })
                .into_iter()
                .filter(|id| focused == Some(*id) || asked.iter().any(|t| *t == id.accesskit_id()))
                .any(|id| ui.ctx().read_response(id).is_some_and(|r| r.clicked()));
        if picked {
            ui.close();
        }
        r
    });
    if picked {
        shown.response.request_focus();
    }
    shown
}

/// Whether something had the keyboard when the window being drawn began, as
/// [`esc_shuts_popups`] saw it.
pub(crate) fn held_before_keys(ctx: &egui::Context) -> bool {
    let kept = before_keys(ctx);
    ctx.data(|d| d.get_temp::<Option<egui::Id>>(kept))
        .flatten()
        .is_some()
}

fn before_keys(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("locus.popup.before", ctx.viewport_id()))
}

/// Tab with a menu, list or colour pop-up open stays with it (#854): into it
/// from outside, and round from one end to the other; Shift+Tab the other way.
/// Esc leaves. A pop-up opened with the mouse has nothing focused in it, and
/// egui's Tab starts at the top of the window, in the menu bar. Called at the
/// end of a pop-up's content.
pub fn tab_into(ui: &Ui) {
    let ctx = ui.ctx();
    let layer = ui.layer_id();
    // egui moves Shift+Tab a frame late, and keeps a Tab nothing took for the
    // next frame: a move made here is made again then.
    let again = tab_again(ctx);
    if let Some((for_layer, to)) = ctx.data(|d| d.get_temp::<(egui::LayerId, egui::Id)>(again))
        && for_layer == layer
    {
        ctx.data_mut(|d| d.remove::<(egui::LayerId, egui::Id)>(again));
        ctx.memory_mut(|m| m.request_focus(to));
    }
    let Some(back) = ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Key {
                key: egui::Key::Tab,
                pressed: true,
                modifiers,
                ..
            } => Some(modifiers.shift),
            _ => None,
        })
    }) else {
        return;
    };
    let entries: Vec<egui::Id> = ctx.viewport(|v| {
        v.this_pass
            .widgets
            .get_layer(layer)
            .filter(|w| w.enabled && w.sense.senses_click() && w.sense.is_focusable())
            .map(|w| w.id)
            .collect()
    });
    let (Some(&first), Some(&last)) = (entries.first(), entries.last()) else {
        return;
    };
    let (start, end) = if back { (last, first) } else { (first, last) };
    // Pop-ups, a submenu among them, are the only foreground layers that take
    // the keyboard.
    let in_pop_up = |id: Option<egui::Id>| {
        id.and_then(|id| ctx.read_response(id))
            .is_some_and(|r| r.layer_id.order == egui::Order::Foreground)
    };
    let kept = before_keys(ctx);
    let before = ctx.data(|d| d.get_temp::<Option<egui::Id>>(kept)).flatten();
    let wrap = before == Some(end);
    let enter = !in_pop_up(before) && !in_pop_up(ctx.memory(|m| m.focused()));
    if wrap || enter {
        ctx.memory_mut(|m| m.request_focus(start));
        ctx.data_mut(|d| d.insert_temp(again, (layer, start)));
        ctx.request_repaint();
    }
}

fn tab_again(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("locus.popup.tab", ctx.viewport_id()))
}

/// A fold arrow's name, and whether what it folds is open (#642).
pub fn name_fold(toggle: Response, name: &str, open: bool) -> Response {
    toggle.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let toggle = named(toggle, name);
    toggle
        .ctx
        .accesskit_node_builder(toggle.id, |n| n.set_expanded(open));
    toggle
}

/// One Esc does one thing (#854): with a list, menu or colour pop-up open,
/// Esc shuts it and goes no further, and the keyboard goes back to what
/// opened it. Called before anything in a viewport reads the keys: egui's
/// own pop-ups leave the key for the window behind them.
pub fn esc_shuts_popups(ctx: &egui::Context) {
    // Where the keyboard was before this frame's keys moved it, for `tab_into`.
    let before = ctx.memory(|m| m.focused());
    let kept = before_keys(ctx);
    ctx.data_mut(|d| d.insert_temp(kept, before));
    let key = egui::Id::unique(("locus.popup.opener", ctx.viewport_id()));
    if !egui::Popup::is_any_open(ctx) {
        let again = tab_again(ctx);
        ctx.data_mut(|d| d.remove::<(egui::LayerId, egui::Id)>(again));
        let focused = ctx.memory(|m| m.focused());
        ctx.data_mut(|d| d.insert_temp(key, focused));
        return;
    }
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        egui::Popup::close_all(ctx);
        if let Some(id) = ctx.data(|d| d.get_temp::<Option<egui::Id>>(key)).flatten() {
            ctx.memory_mut(|m| m.request_focus(id));
        }
    }
}

fn last_focus_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("locus.focus.last", ctx.viewport_id()))
}

/// Called at the end of a frame: who has the keyboard, for the next one's
/// [`last_focus`]. egui takes the focus on Esc before anything runs, so
/// the frame that reads the key can't ask.
pub fn note_focus(ctx: &egui::Context) {
    let key = last_focus_id(ctx);
    let focused = ctx.memory(|m| m.focused());
    ctx.data_mut(|d| d.insert_temp(key, focused));
}

/// Who had the keyboard when the last frame ended.
pub fn last_focus(ctx: &egui::Context) -> Option<egui::Id> {
    let key = last_focus_id(ctx);
    ctx.data(|d| d.get_temp::<Option<egui::Id>>(key)).flatten()
}

/// The modifier keys held when the pointer was released this frame, else
/// the ones held now. `i.modifiers` is the state at the END of the frame, so
/// a quick click (key down, press, release and key up in one frame) reads as
/// unmodified; the release event itself carries what was held (#642).
pub fn modifiers_at_click(ui: &Ui) -> egui::Modifiers {
    ui.input(|i| {
        i.events
            .iter()
            .rev()
            .find_map(|e| match e {
                egui::Event::PointerButton {
                    pressed: false,
                    modifiers,
                    ..
                } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or(i.modifiers)
    })
}

/// Give a control the name a screen reader or voice control uses for it
/// (#642). Call it after `on_hover_text`, which otherwise names the control
/// by its whole tooltip.
pub fn named(resp: Response, name: &str) -> Response {
    resp.ctx
        .accesskit_node_builder(resp.id, |n| n.set_label(name));
    resp
}

/// Name a control and describe it from its tooltip without saying the name
/// twice (#642): a tooltip starts "Parallel (P)\n…", and a screen reader
/// that read it whole said "Parallel Parallel Select two lines …". The
/// description keeps the key ("Shortcut P") and the lines after the first,
/// and leaves out the drag-to-reorder instruction, which is not about what
/// the button does.
pub fn named_tip(resp: Response, name: &str, tip: &str) -> Response {
    let mut lines = tip.lines();
    let first = lines.next().unwrap_or("");
    // "Undo Delete (Ctrl+Z)" -> the name "Undo Delete" and the key "Ctrl+Z".
    let first = first.split("  \u{b7}").next().unwrap_or(first).trim();
    let (label, key) = match first.strip_suffix(')').and_then(|f| f.rsplit_once(" (")) {
        Some((label, key)) => (label.trim(), key.trim()),
        None => (first, ""),
    };
    let label = if label.is_empty() { name } else { label };
    let mut said = Vec::new();
    if !key.is_empty() {
        said.push(format!("Shortcut {key}"));
    }
    said.extend(
        lines
            .filter(|l| !l.starts_with("Drag to reorder"))
            .map(str::to_owned),
    );
    let said = said.join(". ");
    resp.ctx.accesskit_node_builder(resp.id, |n| {
        n.set_label(label);
        if said.is_empty() {
            n.clear_description();
        } else {
            n.set_description(said);
        }
    });
    resp
}

/// Make a text label a live region that says `said` instead of its visible
/// text (#642). A text label's spoken name is its *value*, not its label:
/// AccessKit takes `Role::Label` names from the value, so `set_label` on it
/// never reached a screen reader (NVDA heard only the visible words, and
/// never the trailing space that makes a repeated message differ).
pub fn say_live(ctx: &egui::Context, id: egui::Id, said: String, live: egui::accesskit::Live) {
    ctx.accesskit_node_builder(id, |n| {
        n.set_value(said);
        n.set_live(live);
    });
}

/// The colour scheme whose colours show under every colour picker (#623).
fn picker_scheme_id() -> egui::Id {
    egui::Id::unique("locus.picker.scheme")
}

/// Sets the scheme the colour pickers show; `None` shows none. Called once
/// a frame by the app, before anything is drawn.
pub fn set_picker_scheme(ctx: &egui::Context, scheme: Option<&LibScheme>) {
    let id = picker_scheme_id();
    ctx.data_mut(|d| match scheme.filter(|s| !s.colours.is_empty()) {
        None => d.remove::<Arc<LibScheme>>(id),
        Some(s) => {
            if d.get_temp::<Arc<LibScheme>>(id).as_deref() != Some(s) {
                d.insert_temp(id, Arc::new(s.clone()));
            }
        }
    });
}

/// `#rrggbb`, as a colour with no name is shown.
#[must_use]
pub fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// One colour of a scheme, as a square to click (#623). Its name and value
/// are its tooltip and its accessible label.
pub fn colour_tile(
    ui: &mut Ui,
    id: egui::Id,
    colour: &LibColour,
    size: f32,
    selected: bool,
) -> Response {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    let resp = ui.interact(rect, id, egui::Sense::click());
    let label = if colour.name.is_empty() {
        hex(colour.rgb)
    } else {
        format!("{} {}", colour.name, hex(colour.rgb))
    };
    let enabled = ui.is_enabled();
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label.clone()));
    if ui.is_rect_visible(rect) {
        let t = tokens(ui);
        let p = ui.painter();
        let [r, g, b] = colour.rgb;
        p.rect_filled(rect.shrink(1.0), 3, Color32::from_rgb(r, g, b));
        let edge = if selected || resp.hovered() || resp.has_focus() {
            Stroke::new(1.5, t.accent)
        } else {
            Stroke::new(1.0, t.line)
        };
        p.rect_stroke(rect, 4, edge, StrokeKind::Inside);
    }
    resp.on_hover_text(label)
}

/// Every slider in the app: egui's, with an edge round its track (#911). The
/// track is filled in the field colour, which is all but the panel's in the
/// light themes, and egui colours the track and the resting handle as one, so
/// the edge is drawn behind the track and the handle keeps its colours.
pub fn slider(ui: &mut Ui, slider: egui::Slider<'_>) -> Response {
    let under = ui.painter().add(egui::Shape::Noop);
    let response = ui.add(slider);
    let t = tokens(ui);
    let rail = egui::Rect::from_min_size(
        egui::pos2(
            response.rect.left(),
            response.rect.center().y - ui.spacing().slider_rail_height / 2.0,
        ),
        vec2(ui.spacing().slider_width, ui.spacing().slider_rail_height),
    );
    ui.painter().set(
        under,
        egui::Shape::rect_filled(
            rail.expand(t.stroke),
            FIELD_RADIUS + t.stroke as u8,
            t.border,
        ),
    );
    response
}

/// The chosen scheme's colours, under a picker's wheel. A click copies the
/// colour into `srgb`; true when one was clicked.
fn picker_scheme(ui: &mut Ui, srgb: &mut [u8; 3]) -> bool {
    let Some(s) = ui.data(|d| d.get_temp::<Arc<LibScheme>>(picker_scheme_id())) else {
        return false;
    };
    let mut clicked = false;
    ui.separator();
    ui.set_max_width(ui.spacing().slider_width);
    ui.add(egui::Label::new(egui::RichText::new(&s.name).small().weak()).truncate());
    egui::ScrollArea::vertical()
        .id_salt("locus.picker.colours")
        .max_height(92.0)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for (i, c) in s.colours.iter().enumerate() {
                    let id = egui::Id::unique(("locus.picker.tile", i));
                    if colour_tile(ui, id, c, 20.0, c.rgb == *srgb).clicked() {
                        *srgb = c.rgb;
                        clicked = true;
                    }
                }
            });
            follow_focus(ui);
        });
    clicked
}

/// The colour picker: numbers, the colour, a saturation and brightness
/// square and a hue bar; true when the colour changed. Drawn as meshes, not
/// with egui's picker: that one's gradients are textures in a cache every
/// window's frame empties, so with two panes in windows of their own they
/// are freed before the main window draws them (#623).
fn picker(ui: &mut Ui, key: egui::Id, srgb: &mut [u8; 3]) -> bool {
    use egui::ecolor::HsvaGamma;
    let before = *srgb;
    let from = |[r, g, b]: [u8; 3]| HsvaGamma::from(Color32::from_rgb(r, g, b));
    // Black and grey have no hue of their own: keep the one being edited.
    let mut hsv = match ui.data(|d| d.get_temp::<([u8; 3], HsvaGamma)>(key)) {
        Some((rgb, hsv)) if rgb == *srgb => hsv,
        _ => from(*srgb),
    };
    ui.horizontal(|ui| {
        for (value, name) in srgb.iter_mut().zip(["R ", "G ", "B "]) {
            ui.add(egui::DragValue::new(value).speed(0.5).prefix(name));
        }
    });
    // The same box as the Colours pane: any hex form, typed or pasted (#808).
    ui.horizontal(|ui| {
        ui.label("Hex");
        crate::views::colours::hex_box(ui, srgb);
    });
    if *srgb != before {
        hsv = from(*srgb);
    }
    let edited = hsv;
    let width = ui.spacing().slider_width;
    let bar = vec2(width, ui.spacing().interact_size.y);
    let (now, _) = ui.allocate_exact_size(bar, egui::Sense::hover());

    let field = |ui: &mut Ui, size: egui::Vec2, label: &'static str| {
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        let enabled = ui.is_enabled();
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, enabled, label));
        let at = resp.interact_pointer_pos().map(|p| {
            let t = (p - rect.min) / rect.size();
            vec2(t.x.clamp(0.0, 1.0), t.y.clamp(0.0, 1.0))
        });
        (rect, at)
    };
    let (square, at) = field(ui, vec2(width, width), "Saturation and brightness");
    if let Some(t) = at {
        (hsv.s, hsv.v) = (t.x, 1.0 - t.y);
    }
    let (hue, at) = field(ui, bar, "Hue");
    if let Some(t) = at {
        hsv.h = t.x;
    }
    if hsv != edited {
        let c = Color32::from(hsv);
        *srgb = [c.r(), c.g(), c.b()];
    }
    ui.data_mut(|d| d.insert_temp(key, (*srgb, hsv)));

    let p = ui.painter();
    let [r, g, b] = *srgb;
    p.rect_filled(now, FIELD_RADIUS, Color32::from_rgb(r, g, b));
    let opaque = |h, s, v| Color32::from(HsvaGamma { h, s, v, a: 1.0 });
    p.add(gradient_mesh(square, [24, 24], |x, y| {
        opaque(hsv.h, x, 1.0 - y)
    }));
    p.add(gradient_mesh(hue, [36, 1], |x, _| opaque(x, 1.0, 1.0)));
    let ring = |c: Color32| {
        let light = u32::from(c.r()) * 3 + u32::from(c.g()) * 6 + u32::from(c.b()) > 1275;
        Stroke::new(
            1.5,
            if light {
                Color32::BLACK
            } else {
                Color32::WHITE
            },
        )
    };
    let at = square.min + square.size() * vec2(hsv.s, 1.0 - hsv.v);
    let chosen = opaque(hsv.h, hsv.s, hsv.v);
    p.circle(at, 8.0, chosen, ring(chosen));
    let at = egui::pos2(hue.left() + hue.width() * hsv.h, hue.center().y);
    let chosen = opaque(hsv.h, 1.0, 1.0);
    p.circle(at, hue.height() * 0.4, chosen, ring(chosen));
    *srgb != before
}

/// A rectangle shaded by `colour_at`, which takes a point as fractions of
/// the width and the height: a grid of `cells` with a colour at each corner.
fn gradient_mesh(
    rect: egui::Rect,
    [columns, rows]: [u32; 2],
    colour_at: impl Fn(f32, f32) -> Color32,
) -> egui::Shape {
    let mut mesh = egui::Mesh::default();
    for row in 0..=rows {
        for column in 0..=columns {
            let t = vec2(column as f32 / columns as f32, row as f32 / rows as f32);
            mesh.colored_vertex(rect.min + rect.size() * t, colour_at(t.x, t.y));
            if column < columns && row < rows {
                let i = row * (columns + 1) + column;
                let below = i + columns + 1;
                mesh.add_triangle(i, i + 1, below);
                mesh.add_triangle(i + 1, below + 1, below);
            }
        }
    }
    egui::Shape::mesh(mesh)
}

/// A swatch `size` px square (the Browser's layer rows use the mockup's
/// small `.sw`). A click opens egui's colour picker, with the chosen colour
/// scheme's colours under it (#623).
pub fn swatch_sized(ui: &mut Ui, srgb: &mut [u8; 3], size: f32) -> Response {
    let radius = if size < SWATCH { 2 } else { FIELD_RADIUS };
    let (rect, mut resp) = ui.allocate_exact_size(vec2(size, size), egui::Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(egui::Role::ColorWell, enabled, "Color");
        info.current_text_value = Some(hex(*srgb));
        info
    });
    let window = egui::Popup::menu(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.spacing_mut().slider_width = 275.0;
            if picker(ui, resp.id.with("locus.picker"), srgb) {
                resp.mark_changed();
            }
            if picker_scheme(ui, srgb) {
                resp.mark_changed();
            }
            tab_into(ui);
        });
    if let Some(window) = window {
        crate::dialog::note_colour_window(&window.response);
    }
    if ui.is_rect_visible(rect) {
        let t = tokens(ui);
        let p = ui.painter();
        let r = rect;
        p.rect_filled(r, 0.0, ui.visuals().panel_fill);
        p.rect_filled(
            r.shrink(1.0),
            radius - 1,
            Color32::from_rgb(srgb[0], srgb[1], srgb[2]),
        );
        let edge = if resp.hovered() || resp.has_focus() {
            t.accent
        } else {
            t.border
        };
        p.rect_stroke(r, radius, Stroke::new(t.stroke, edge), StrokeKind::Inside);
    }
    resp
}

/// A panel frame in `fill` with no inner margin change (app bar, status
/// bar, pane headers).
pub fn bar(ui: &egui::Ui, fill: Color32) -> egui::Frame {
    egui::Frame::side_top_panel(ui.style())
        .fill(fill)
        .stroke(Stroke::new(1.0, tokens(ui).line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    /// #808: the picker has the hex box every colour picker shares. A code
    /// pasted in, in any of its forms, sets the colour; one that is no colour
    /// changes nothing.
    /// #854: a screen reader's click on a row shuts a list of one pick.
    #[test]
    #[allow(clippy::expect_used, clippy::unwrap_used)]
    fn a_readers_pick_shuts_a_list() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut picked = 0;
        let mut frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut button = egui::Id::NULL;
            let out = ctx.run_ui(input, |ui| {
                let combo = egui::ComboBox::from_id_salt("test").selected_text("list");
                button = super::pick_one(combo, ui, |ui| {
                    ui.selectable_value(&mut picked, 1, "Other");
                })
                .response
                .id;
            });
            let out = out.cleared();
            (button, out.platform_output.accesskit_update.unwrap().nodes)
        };
        let (button, _) = frame(Vec::new());
        egui::Popup::open_id(&ctx, button.with("popup"));
        let _ = frame(Vec::new());
        let (_, nodes) = frame(Vec::new());
        let row = nodes.iter().find(|(_, n)| n.label() == Some("Other"));
        let click = egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Click,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: row.expect("the list is open").0,
            data: None,
        };
        let _ = frame(vec![egui::Event::AccessKitActionRequest(click)]);
        assert!(!egui::Popup::is_any_open(&ctx), "shut");
        assert_eq!(picked, 1);
    }

    #[test]
    fn the_picker_takes_a_pasted_hex_code() {
        let tab = || egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        for (pasted, want) in [
            ("#1F6FD1", [0x1f, 0x6f, 0xd1]),
            ("1f6fd1", [0x1f, 0x6f, 0xd1]),
            ("#fa0", [0xff, 0xaa, 0x00]),
            ("ABC", [0xaa, 0xbb, 0xcc]),
            ("zzz", [10, 20, 30]),
            ("#12345", [10, 20, 30]),
        ] {
            let ctx = egui::Context::default();
            let mut srgb = [10, 20, 30];
            let frame = |events: Vec<egui::Event>, srgb: &mut [u8; 3]| {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(800.0, 800.0),
                    )),
                    events,
                    ..egui::RawInput::default()
                };
                let _ = ctx
                    .run_ui(input, |ui| {
                        ui.spacing_mut().slider_width = 200.0;
                        picker(ui, egui::Id::unique("test"), srgb);
                    })
                    .cleared();
            };
            frame(Vec::new(), &mut srgb);
            // R, G, B, then the hex box.
            for _ in 0..4 {
                frame(vec![tab()], &mut srgb);
            }
            frame(Vec::new(), &mut srgb);
            frame(vec![egui::Event::Paste(pasted.to_owned())], &mut srgb);
            assert_eq!(srgb, want, "{pasted:?}");
        }
    }

    /// #623: the picker's square and hue bar set the colour.
    #[cfg(debug_assertions)] // finds the widgets by label, a debug-build facility
    #[test]
    fn the_picker_square_and_hue_bar_set_the_colour() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|s| s.debug.show_interactive_widgets = true);
        let mut srgb = [255, 0, 0];
        let frame = |events: Vec<egui::Event>, srgb: &mut [u8; 3]| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(800.0, 800.0),
                )),
                events,
                ..egui::RawInput::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    ui.spacing_mut().slider_width = 200.0;
                    picker(ui, egui::Id::unique("test"), srgb);
                })
                .cleared();
        };
        let find = |label: &str| {
            ctx.viewport(|v| {
                let mut all = v.prev_pass.widgets.layers().flat_map(|(_, w)| w.iter());
                all.find(|w| {
                    let info = v.prev_pass.widgets.info(w.id);
                    info.is_some_and(|i| i.label.as_deref() == Some(label))
                })
                .map(|w| w.rect)
            })
        };
        let click = |at: egui::Pos2, srgb: &mut [u8; 3]| {
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(at)], srgb);
            frame(vec![press(true)], srgb);
            frame(vec![press(false)], srgb);
            frame(vec![], srgb);
        };
        frame(vec![], &mut srgb);
        frame(vec![], &mut srgb);
        let (Some(square), Some(hue)) = (find("Saturation and brightness"), find("Hue")) else {
            panic!("the square or the hue bar is missing");
        };
        assert_eq!(srgb, [255, 0, 0], "drawing changes nothing");
        click(square.left_bottom() + vec2(100.0, -0.5), &mut srgb);
        assert!(srgb.iter().all(|c| *c < 8), "the bottom is black: {srgb:?}");
        click(hue.left_center() + vec2(hue.width() / 3.0, 0.0), &mut srgb);
        click(square.right_top() + vec2(-0.5, 0.5), &mut srgb);
        let [r, g, b] = srgb;
        assert!(
            g > 240 && r < 40 && b < 40,
            "a third along is green: {srgb:?}"
        );
    }

    /// #623: the chosen scheme's colours are under the picker, and a click
    /// on one copies it in and reports a change.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_picker_takes_a_colour_from_the_scheme() {
        let ctx = egui::Context::default();
        let scheme = LibScheme {
            uid: 1,
            name: "Autumn".to_owned(),
            colours: vec![
                LibColour {
                    name: "Rust".to_owned(),
                    rgb: [183, 65, 14],
                },
                LibColour {
                    name: String::new(),
                    rgb: [255, 191, 0],
                },
            ],
        };
        let mut srgb = [0, 0, 0];
        let frame = |events: Vec<egui::Event>, srgb: &mut [u8; 3]| {
            let mut changed = false;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(800.0, 800.0),
                )),
                events,
                ..egui::RawInput::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    set_picker_scheme(ui.ctx(), Some(&scheme));
                    changed = swatch(ui, srgb).changed();
                })
                .cleared();
            changed
        };
        let click = |at: egui::Pos2| {
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            [
                vec![egui::Event::PointerMoved(at), press(true)],
                vec![press(false)],
                vec![],
                vec![],
            ]
        };
        frame(vec![], &mut srgb);
        for e in click(egui::pos2(16.0, 16.0)) {
            frame(e, &mut srgb);
        }
        assert!(egui::Popup::is_any_open(&ctx), "opened");
        assert_eq!(srgb, [0, 0, 0], "opening changes nothing");
        let tile = egui::Id::unique(("locus.picker.tile", 1usize));
        let at = ctx.read_response(tile).unwrap().rect.center();
        let mut changed = false;
        for e in click(at) {
            changed |= frame(e, &mut srgb);
        }
        assert_eq!(srgb, [255, 191, 0]);
        assert!(changed, "the caller is told");
        assert!(
            egui::Popup::is_any_open(&ctx),
            "stays open, as the wheel does"
        );
    }

    /// #854: a long scheme scrolls, and the colour with the ring is never
    /// left outside it.
    #[test]
    fn the_ringed_colour_of_a_long_scheme_is_in_view() {
        let ctx = egui::Context::default();
        let scheme = LibScheme {
            uid: 2,
            name: "Long".to_owned(),
            colours: (0..80)
                .map(|i| LibColour {
                    name: String::new(),
                    rgb: [i, 0, 0],
                })
                .collect(),
        };
        let mut srgb = [0, 0, 0];
        let mut clock = 0.0;
        let mut frame = |events: Vec<egui::Event>| {
            clock += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(800.0, 800.0),
                )),
                time: Some(clock),
                events,
                ..egui::RawInput::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    set_picker_scheme(ui.ctx(), Some(&scheme));
                    swatch(ui, &mut srgb);
                })
                .cleared();
        };
        let press = |pressed| egui::Event::PointerButton {
            pos: egui::pos2(16.0, 16.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![]);
        frame(vec![
            egui::Event::PointerMoved(egui::pos2(16.0, 16.0)),
            press(true),
        ]);
        frame(vec![press(false)]);
        frame(vec![]);
        let tiles: Vec<egui::Id> = (0..80usize)
            .map(|i| egui::Id::unique(("locus.picker.tile", i)))
            .collect();
        let mut seen = 0;
        for modifiers in [egui::Modifiers::NONE, egui::Modifiers::SHIFT] {
            for press_nr in 0..100 {
                for pressed in [true, false] {
                    frame(vec![egui::Event::Key {
                        key: egui::Key::Tab,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers,
                    }]);
                }
                for _ in 0..30 {
                    frame(vec![]);
                }
                let focused = ctx.memory(|m| m.focused());
                if let Some(id) = focused.filter(|id| tiles.contains(id)) {
                    seen += 1;
                    let r = ctx.read_response(id).map(|r| (r.interact_rect, r.rect));
                    assert!(
                        r.is_some_and(|(shown, all)| shown.height() >= all.height() - 0.5),
                        "{modifiers:?} {press_nr}: {r:?}"
                    );
                }
            }
        }
        assert!(seen > 80, "only {seen} stops on a colour");
    }

    #[test]
    fn an_empty_scheme_shows_nothing_under_the_picker() {
        let ctx = egui::Context::default();
        let empty = LibScheme {
            uid: 1,
            name: "Empty".to_owned(),
            colours: Vec::new(),
        };
        set_picker_scheme(&ctx, Some(&empty));
        assert!(ctx.data(|d| d.get_temp::<Arc<LibScheme>>(picker_scheme_id()).is_none()));
    }

    /// The token values are the mockup's.
    #[test]
    fn tokens_are_the_mockups() {
        assert_eq!(LIGHT.accent, Color32::from_rgb(0x1c, 0x64, 0xbc));
        assert_eq!(DARK.panel, Color32::from_rgb(0x2a, 0x2f, 0x38));
        let v = visuals(&DARK, true);
        assert!(v.dark_mode);
        assert_eq!(v.panel_fill, DARK.panel);
        assert_eq!(v.selection.bg_fill, DARK.accent_soft);
        assert!(!visuals(&LIGHT, false).dark_mode);
    }

    /// #384: fields and buttons are the mockup's `.fld` / `.btn` (canvas
    /// fill, 1 px line border, radius 4, accent border when focused) and the
    /// controls its sizes, in both themes, from this one style.
    #[test]
    fn controls_are_the_mockups() {
        let ctx = egui::Context::default();
        install(&ctx);
        for (theme, t) in [(Theme::Light, LIGHT), (Theme::Dark, DARK)] {
            let s = ctx.style_of(theme);
            let w = &s.visuals.widgets.inactive;
            assert_eq!(w.weak_bg_fill, t.canvas);
            assert_eq!(w.bg_stroke, Stroke::new(1.0, t.border));
            assert_eq!(w.corner_radius, CornerRadius::same(4));
            assert_eq!(s.visuals.text_edit_bg_color(), t.canvas);
            assert_eq!(s.visuals.selection.stroke.color, t.accent);
            assert_eq!(s.spacing.interact_size.y, 22.0);
            assert_eq!(s.spacing.icon_width, 13.0);
        }
    }

    /// The shared check box toggles, reports itself as a check box, and is
    /// filled with the accent when ticked.
    #[test]
    #[allow(clippy::expect_used)]
    fn the_check_box_toggles_and_is_a_check_box() {
        let ctx = egui::Context::default();
        install(&ctx);
        ctx.enable_accesskit();
        let mut on = false;
        let run = |on: &mut bool, click: bool| {
            let mut input = egui::RawInput::default();
            if click {
                let at = pos2(5.0, 11.0);
                input.events = vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ];
            }
            ctx.run_ui(input, |ui| {
                checkbox(ui, on, "Snap");
            })
            .cleared()
        };
        let _ = run(&mut on, false);
        let out = run(&mut on, true);
        assert!(on, "a click on the box ticks it");
        let tree = out.platform_output.accesskit_update.expect("accesskit");
        assert!(tree.nodes.iter().any(|(_, n)| {
            n.role() == egui::accesskit::Role::CheckBox && n.label() == Some("Snap")
        }));
    }

    /// The shared segmented switch reports a click on another option only.
    #[test]
    fn segmented_reports_a_new_choice() {
        let ctx = egui::Context::default();
        install(&ctx);
        let mut got = None;
        let _ = ctx
            .run_ui(egui::RawInput::default(), |ui| {
                got = segmented(ui, 1, &[(1, "mm"), (2, "in")]);
            })
            .cleared();
        assert_eq!(got, None, "nothing clicked");
    }

    /// #642 stage 4: reduced motion zeroes egui's easing in both themes and
    /// turning it off restores it; the setting maps the system's ask.
    #[test]
    fn reduced_motion_stops_the_easing_and_can_be_undone() {
        use crate::settings::ReduceMotion;
        let ctx = egui::Context::default();
        install(&ctx);
        let normal = egui::Style::default().animation_time;
        assert!(normal > 0.0);
        set_reduced_motion(&ctx, true);
        for theme in [Theme::Light, Theme::Dark] {
            assert_eq!(ctx.style_of(theme).animation_time, 0.0);
        }
        set_reduced_motion(&ctx, false);
        for theme in [Theme::Light, Theme::Dark] {
            assert_eq!(ctx.style_of(theme).animation_time, normal);
        }
        assert!(ReduceMotion::On.reduced(false));
        assert!(!ReduceMotion::Off.reduced(true));
        assert!(ReduceMotion::System.reduced(true));
        assert!(!ReduceMotion::System.reduced(false));
        // Each target offers only choices that do something (#782).
        #[cfg(not(target_arch = "wasm32"))]
        {
            assert_eq!(ReduceMotion::CHOICES, [ReduceMotion::Off, ReduceMotion::On]);
            assert_eq!(ReduceMotion::default(), ReduceMotion::Off);
            assert_eq!(ReduceMotion::System.offered(), ReduceMotion::Off);
        }
        #[cfg(target_arch = "wasm32")]
        assert_eq!(
            ReduceMotion::CHOICES,
            [ReduceMotion::System, ReduceMotion::Off, ReduceMotion::On]
        );
    }

    /// WCAG 2.x contrast ratio of two sRGB colours.
    fn contrast(a: Color32, b: Color32) -> f64 {
        let lum = |c: Color32| {
            let f = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.039_28 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// #642 stage 4, WCAG 2.2 AA in both themes: text 4.5:1 (1.4.3) on every
    /// surface it is drawn on, and the parts of a control that identify it,
    /// 3:1 (1.4.11). `line` is decoration and exempt.
    #[test]
    fn tokens_meet_wcag_in_every_palette() {
        let mut failed = Vec::new();
        let mut check = |theme: &str, what: &str, fg: Color32, bg: Color32, need: f64| {
            let got = contrast(fg, bg);
            if got < need {
                failed.push(format!("{theme}: {what} is {got:.2}:1, needs {need}:1"));
            }
        };
        for (name, t, text, ui) in [
            ("light", LIGHT, 4.5, 3.0),
            ("dark", DARK, 4.5, 3.0),
            ("high-contrast light", HC_LIGHT, 7.0, 4.5),
            ("high-contrast dark", HC_DARK, 7.0, 4.5),
        ] {
            // Text on every surface.
            for (surface, bg) in [
                ("chrome", t.chrome),
                ("panel", t.panel),
                ("panel_2", t.panel_2),
                ("canvas", t.canvas),
                ("accent_soft", t.accent_soft),
            ] {
                check(name, &format!("ink on {surface}"), t.ink, bg, text);
                check(name, &format!("muted on {surface}"), t.muted, bg, text);
            }
            // Accent text (links, active controls) on what it sits on.
            for (surface, bg) in [
                ("panel", t.panel),
                ("panel_2", t.panel_2),
                ("canvas", t.canvas),
                ("accent_soft", t.accent_soft),
            ] {
                check(
                    name,
                    &format!("accent text on {surface}"),
                    t.accent,
                    bg,
                    text,
                );
            }
            check(name, "accent_ink on accent", t.accent_ink, t.accent, text);
            // Control edges and the accent ring against their surroundings.
            for (surface, bg) in [
                ("chrome", t.chrome),
                ("panel", t.panel),
                ("panel_2", t.panel_2),
                ("canvas", t.canvas),
            ] {
                check(name, &format!("border on {surface}"), t.border, bg, ui);
                check(name, &format!("accent ring on {surface}"), t.accent, bg, ui);
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    /// #911: the edge round a slider's track is seen on the panel, in all
    /// four themes, and follows the track; the handle keeps its fill.
    #[test]
    fn a_slider_track_has_an_edge_in_every_theme() {
        let ctx = egui::Context::default();
        install(&ctx);
        for high in [false, true] {
            set_high_contrast(&ctx, high);
            for theme in [Theme::Light, Theme::Dark] {
                ctx.set_theme(theme);
                let mut value = 50.0;
                let (mut rect, mut t) = (egui::Rect::NOTHING, LIGHT);
                let mut out = None;
                for _ in 0..2 {
                    let frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                        t = tokens(ui);
                        ui.spacing_mut().slider_width = 200.0;
                        rect = slider(ui, egui::Slider::new(&mut value, 0.0..=100.0)).rect;
                    });
                    out = Some(crate::testutil::Cleared::cleared(frame));
                }
                let Some(out) = out else {
                    panic!("no frame");
                };
                let rects: Vec<_> = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Rect(r) => Some((r.rect, r.fill)),
                        _ => None,
                    })
                    .collect();
                let edge = rects.iter().position(|r| r.1 == t.border);
                let track = rects
                    .iter()
                    .position(|r| r.1 == t.canvas && (r.0.height() - 8.0).abs() < 0.5);
                let (Some(edge), Some(track)) = (edge, track) else {
                    panic!("no edge or track in {rects:?}");
                };
                assert!(edge < track, "the edge is drawn over the track");
                assert_eq!(rects[edge].0, rects[track].0.expand(t.stroke));
                assert!((rects[track].0.left() - rect.left()).abs() < 1.0);
                let need = if high { 4.5 } else { 3.0 };
                assert!(contrast(t.border, t.panel) >= need, "{theme:?} {high}");
                let v = ctx.style_of(theme).visuals.clone();
                assert_eq!(v.widgets.inactive.bg_fill, t.canvas, "the handle");
            }
        }
    }

    /// #911: a slider added straight to a `Ui` would have no edge.
    #[test]
    fn every_slider_is_drawn_with_the_edge() {
        fn walk(dir: &std::path::Path, bare: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                panic!("cannot read {}", dir.display());
            };
            for path in entries.flatten().map(|e| e.path()) {
                if path.is_dir() {
                    walk(&path, bare);
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let text: String = text.split_whitespace().collect();
                let all = text.matches("egui::Slider::new(").count();
                let wrapped = text.matches("slider(ui,egui::Slider::new(").count();
                // The test above and these patterns.
                if all != wrapped && !path.ends_with("theme.rs") {
                    bare.push(path.display().to_string());
                }
            }
        }
        let mut bare = Vec::new();
        walk(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut bare,
        );
        assert!(bare.is_empty(), "use theme::slider: {bare:?}");
    }

    /// The styles egui draws from the tokens keep the ratios: its derived
    /// weak and disabled text, and the stroke of every interactive state.
    #[test]
    fn the_installed_styles_meet_wcag_aa() {
        let ctx = egui::Context::default();
        install(&ctx);
        for high in [false, true] {
            set_high_contrast(&ctx, high);
            let (text, ui) = if high { (7.0, 4.5) } else { (4.5, 3.0) };
            let sets = if high {
                [(Theme::Light, HC_LIGHT), (Theme::Dark, HC_DARK)]
            } else {
                [(Theme::Light, LIGHT), (Theme::Dark, DARK)]
            };
            for (theme, t) in sets {
                let v = ctx.style_of(theme).visuals.clone();
                for (what, fg, bg) in [
                    ("weak text on panel", v.weak_text_color(), t.panel),
                    ("weak text on canvas", v.weak_text_color(), t.canvas),
                    ("hyperlink on panel", v.hyperlink_color, t.panel),
                    (
                        "inactive text on its field",
                        v.widgets.inactive.fg_stroke.color,
                        t.canvas,
                    ),
                    (
                        "hovered text on its button",
                        v.widgets.hovered.fg_stroke.color,
                        t.accent_soft,
                    ),
                    (
                        "active text on its button",
                        v.widgets.active.fg_stroke.color,
                        t.accent_soft,
                    ),
                    (
                        "open text on its button",
                        v.widgets.open.fg_stroke.color,
                        t.accent_soft,
                    ),
                ] {
                    assert!(
                        contrast(fg, bg) >= text,
                        "{theme:?}: {what} {:.2}",
                        contrast(fg, bg)
                    );
                }
                for (what, edge, bg) in [
                    ("inactive edge", v.widgets.inactive.bg_stroke.color, t.panel),
                    ("hovered edge", v.widgets.hovered.bg_stroke.color, t.panel),
                    ("selection ring", v.selection.stroke.color, t.panel),
                ] {
                    assert!(
                        contrast(edge, bg) >= ui,
                        "{theme:?}: {what} {:.2}",
                        contrast(edge, bg)
                    );
                }
            }
        }
    }

    /// #642 stage 4: the contrast switch swaps the tokens `tokens()` reads and
    /// the styles egui draws, and back; each target offers only choices that
    /// do something (#782).
    #[test]
    fn high_contrast_switches_tokens_and_styles_and_choices_fit_the_target() {
        use crate::settings::Contrast;
        let ctx = egui::Context::default();
        install(&ctx);
        set_high_contrast(&ctx, true);
        assert_eq!(ctx.style_of(Theme::Dark).visuals.panel_fill, HC_DARK.panel);
        assert_eq!(
            ctx.style_of(Theme::Light).visuals.panel_fill,
            HC_LIGHT.panel
        );
        assert_eq!(
            ctx.style_of(Theme::Light)
                .visuals
                .widgets
                .inactive
                .bg_stroke
                .width,
            2.0
        );
        let mut seen = None;
        let _ = ctx
            .run_ui(egui::RawInput::default(), |ui| seen = Some(tokens(ui)))
            .cleared();
        assert!(seen == Some(HC_LIGHT) || seen == Some(HC_DARK), "{seen:?}");
        set_high_contrast(&ctx, false);
        assert_eq!(ctx.style_of(Theme::Dark).visuals.panel_fill, DARK.panel);
        assert!(Contrast::High.high(false));
        assert!(!Contrast::Normal.high(true));
        assert!(Contrast::System.high(true));
        assert!(!Contrast::System.high(false));
        #[cfg(not(target_arch = "wasm32"))]
        {
            assert_eq!(Contrast::CHOICES, [Contrast::Normal, Contrast::High]);
            assert_eq!(Contrast::default(), Contrast::Normal);
            assert_eq!(Contrast::System.offered(), Contrast::Normal);
        }
        #[cfg(target_arch = "wasm32")]
        assert_eq!(
            Contrast::CHOICES,
            [Contrast::System, Contrast::Normal, Contrast::High]
        );
    }

    /// Installed for both themes, so View ▸ Theme switches the palette.
    #[test]
    fn both_themes_are_installed() {
        let ctx = egui::Context::default();
        install(&ctx);
        assert_eq!(ctx.style_of(Theme::Dark).visuals.panel_fill, DARK.panel);
        assert_eq!(ctx.style_of(Theme::Light).visuals.panel_fill, LIGHT.panel);
    }

    /// #588: a drag changes a plain number (Live, then one Done), Shift is
    /// finer, a click types, and an expression is never overwritten.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_text_field_drags_its_number() {
        let ctx = egui::Context::default();
        let at = egui::pos2(20.0, 10.0);
        let mut time = 0.0;
        let mut frame = |text: &mut String, shift: bool, events: Vec<egui::Event>| {
            time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(300.0, 100.0),
                )),
                time: Some(time),
                // Modifiers arrive as an event since egui 0.36.
                events: std::iter::once(egui::Event::ModifiersChanged(egui::Modifiers {
                    shift,
                    ..egui::Modifiers::NONE
                }))
                .chain(events)
                .collect(),
                ..egui::RawInput::default()
            };
            let mut out = (None, false);
            let _ = ctx
                .run_ui(input, |ui| {
                    let r = ui.add(egui::TextEdit::singleline(text).desired_width(60.0));
                    out = (drag_text(ui, &r, text, DragStep::degrees()), r.has_focus());
                })
                .cleared();
            out
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let moved = |x: f32| egui::Event::PointerMoved(at + vec2(x, 0.0));
        for (start, shift, want) in [
            ("79", false, "94"),
            ("79", true, "80.5"),
            ("sweep / 2", false, "sweep / 2"),
        ] {
            let mut text = start.to_owned();
            frame(&mut text, shift, vec![]);
            frame(&mut text, shift, vec![moved(0.0)]);
            frame(&mut text, shift, vec![button(at, true)]);
            let mut edits = Vec::new();
            for x in [10.0, 20.0, 30.0] {
                edits.extend(frame(&mut text, shift, vec![moved(x)]).0);
            }
            let end = at + vec2(30.0, 0.0);
            edits.extend(frame(&mut text, shift, vec![button(end, false)]).0);
            assert_eq!(text, want);
            let done = edits.iter().filter(|e| matches!(e, Edit::Done(_))).count();
            assert_eq!(done, usize::from(start != want), "{edits:?}");
            assert!(!frame(&mut text, shift, vec![]).1, "not focused by a drag");
        }
        // A click types.
        let mut text = "5".to_owned();
        frame(&mut text, false, vec![moved(0.0)]);
        frame(&mut text, false, vec![button(at, true)]);
        frame(&mut text, false, vec![button(at, false)]);
        assert!(frame(&mut text, false, vec![]).1);
        frame(&mut text, false, vec![egui::Event::Text("a/2".to_owned())]);
        assert_eq!(text, "a/2");
    }

    /// #517: a length field reads and shows inches, and stays mm inside.
    #[test]
    fn a_length_field_shows_the_display_unit() {
        let ctx = egui::Context::default();
        let shown = |units| {
            set_units(&ctx, units);
            let mut mm = 25.4;
            let out = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    let units = super::units(ui);
                    ui.add(egui::DragValue::new(&mut mm).length(units));
                })
                .cleared();
            let texts = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            });
            texts.collect::<Vec<_>>().concat()
        };
        assert_eq!(shown(Units::Mm), "25.4 mm");
        assert_eq!(shown(Units::Inch), "1 in");
    }

    /// #517: a preset grid wraps inside a narrow pane, and a click reports
    /// the cell.
    #[test]
    fn a_preset_grid_wraps_and_reports_a_click() {
        let names = ["One", "Two", "A rather long preset name", "Four", "Five"];
        let cells: Vec<PresetCell<'_>> = names
            .iter()
            .map(|n| PresetCell {
                name: n,
                tip: String::new(),
                selected: false,
            })
            .collect();
        let ctx = egui::Context::default();
        let width = 200.0;
        let rects: std::cell::RefCell<Vec<egui::Rect>> = std::cell::RefCell::default();
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(width, 600.0),
                )),
                events,
                ..egui::RawInput::default()
            };
            let mut got = None;
            let out = ctx
                .run_ui(input, |ui| {
                    let paint = |p: &egui::Painter, r: egui::Rect, _: usize| {
                        rects.borrow_mut().push(r);
                        p.rect_filled(r, 0.0, Color32::RED);
                    };
                    got = preset_grid(ui, &cells, &paint);
                })
                .cleared();
            let right = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.visual_bounding_rect().right()),
                    _ => None,
                })
                .fold(0.0_f32, f32::max);
            (got, right)
        };
        let _ = frame(Vec::new());
        rects.borrow_mut().clear();
        let (_, right) = frame(Vec::new());
        let rects = rects.borrow().clone();
        assert!(right <= width, "a name runs to {right}");
        // 200 wide holds two 76 px cells: three rows for five cells.
        assert!(rects.iter().all(|r| r.right() <= width), "{rects:?}");
        let rows = rects
            .iter()
            .map(|r| r.top().round() as i32)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(rows.len(), 3, "{rects:?}");
        let at = rects[3].center();
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut clicked = None;
        for e in [
            vec![egui::Event::PointerMoved(at)],
            vec![press(true)],
            vec![press(false)],
            Vec::new(),
        ] {
            clicked = clicked.or(frame(e).0);
        }
        assert_eq!(clicked, Some(Click::Pick(3)));
    }

    /// #517: in a form grid, which doesn't limit its cells, a preset grid
    /// still stays inside the visible pane.
    #[test]
    fn a_preset_grid_in_a_form_grid_stays_in_the_pane() {
        let cells: Vec<PresetCell<'_>> = ["a", "b", "c", "d"]
            .iter()
            .map(|n| PresetCell {
                name: n,
                tip: String::new(),
                selected: false,
            })
            .collect();
        let ctx = egui::Context::default();
        let visible = 150.0;
        let rects: std::cell::RefCell<Vec<egui::Rect>> = std::cell::RefCell::default();
        let frame = || {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(600.0, 600.0),
                )),
                ..egui::RawInput::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    // The pane shows only the left part of what is laid out.
                    ui.set_clip_rect(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(visible, 600.0),
                    ));
                    egui::Grid::new("form").show(ui, |ui| {
                        ui.label("Dashes");
                        let paint = |_: &egui::Painter, r: egui::Rect, _: usize| {
                            rects.borrow_mut().push(r);
                        };
                        preset_grid(ui, &cells, &paint);
                        ui.end_row();
                    });
                })
                .cleared();
        };
        frame();
        rects.borrow_mut().clear();
        frame();
        let rects = rects.borrow();
        assert_eq!(rects.len(), 4);
        assert!(
            rects.iter().all(|r| r.right() <= visible),
            "a cell is cut off: {rects:?}"
        );
    }

    /// #843: a screen reader's own click or focus counts as the keyboard,
    /// so the ring shows where it says the focus is. A focus request for
    /// what already has the focus is an echo, and changes nothing.
    #[test]
    fn a_screen_readers_requests_count_as_the_keyboard() {
        use egui::accesskit::{Action, ActionRequest, TreeId};
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        super::install(&ctx);
        let ids = std::cell::Cell::new([None; 2]);
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                events,
                focused: true,
                ..Default::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    let a = super::named(ui.label("a"), "a").id;
                    let a = ui
                        .interact(ui.min_rect(), a.with("a"), egui::Sense::click())
                        .id;
                    let b = ui
                        .interact(ui.min_rect(), a.with("b"), egui::Sense::click())
                        .id;
                    ids.set([Some(a), Some(b)]);
                })
                .cleared();
        };
        let ask = |action, id: Option<egui::Id>| {
            vec![egui::Event::AccessKitActionRequest(ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: id.unwrap_or(egui::Id::NULL).accesskit_id(),
                data: None,
            })]
        };
        let mouse = || {
            vec![egui::Event::PointerButton {
                pos: egui::pos2(500.0, 500.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        frame(Vec::new());
        let [a, b] = ids.get();
        assert!(!super::by_keyboard(&ctx));

        frame(ask(Action::Focus, a));
        assert!(super::by_keyboard(&ctx), "focus moved by the reader");

        // After the mouse, the page hears of the focus and hands it back.
        frame(mouse());
        ctx.memory_mut(|m| {
            if let Some(a) = a {
                m.request_focus(a);
            }
        });
        frame(Vec::new());
        assert_eq!(ctx.memory(|m| m.focused()), a);
        frame(ask(Action::Focus, a));
        assert!(!super::by_keyboard(&ctx), "an echo of the program's own");

        frame(ask(Action::Click, b));
        assert!(super::by_keyboard(&ctx), "pressed by the reader");
    }
}
