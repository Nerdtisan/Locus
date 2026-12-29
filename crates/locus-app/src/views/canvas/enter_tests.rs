// SPDX-License-Identifier: AGPL-3.0-or-later
//! Enter typed in a dialog's field applies the dialog (#1028): these type
//! into the drawn field, the pointer on the dialog, and press Enter.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::modify_tool::{Modify, TransformMode};
use crate::testutil::Cleared as _;
use crate::tool::ToolEvent;
use crate::tools::{Pick, Tool};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Vec2 as EVec2};
use locus_doc::Document;
use locus_geom::Vec2;

/// One frame of the canvas with these events; every text drawn and where.
fn frame(c: &mut AppState, ctx: &egui::Context, events: Vec<Event>) -> Vec<(String, Pos2)> {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            Pos2::ZERO,
            EVec2::new(1600.0, 1000.0),
        )),
        events,
        ..egui::RawInput::default()
    };
    let settings = Settings::default();
    let mut status = Status::default();
    let out = ctx
        .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
        .cleared();
    out.shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((
                t.galley.text().to_owned(),
                t.pos + t.galley.rect.center().to_vec2(),
            )),
            _ => None,
        })
        .collect()
}

fn key(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    }
}

fn press(c: &mut AppState, ctx: &egui::Context, k: Key) {
    for pressed in [true, false] {
        frame(c, ctx, vec![key(k, pressed, Modifiers::NONE)]);
    }
}

/// Click the first field showing `shown`, replace its text with `typed`.
fn type_in(c: &mut AppState, ctx: &egui::Context, shown: &str, typed: &str) {
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts = frame(c, ctx, Vec::new());
    }
    let at = texts
        .iter()
        .find(|t| t.0 == shown)
        .unwrap_or_else(|| panic!("no field showing {shown} in {texts:?}"))
        .1;
    let button = |pressed| Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    frame(c, ctx, vec![Event::PointerMoved(at)]);
    frame(c, ctx, vec![button(true)]);
    frame(c, ctx, vec![button(false)]);
    frame(c, ctx, Vec::new());
    frame(c, ctx, vec![key(Key::A, true, Modifiers::COMMAND)]);
    frame(c, ctx, vec![Event::Text(typed.to_owned())]);
    assert!(
        ctx.memory(|m| m.focused()).is_some(),
        "the field has the keys"
    );
}

fn held(c: &AppState) -> String {
    let doc = c.doc.sketcher.document();
    let entities: Vec<_> = doc.entities().iter().collect();
    format!(
        "{entities:?} {} {}",
        doc.constraints().len(),
        doc.recipes().len()
    )
}

/// Enter applied the dialog once: the drawing changed, one Undo puts it
/// back and the tool is done.
fn applied_once(c: &mut AppState, before: &str) {
    assert_ne!(held(c), before, "applied: {:?}", c.doc.notice);
    c.undo();
    assert_eq!(held(c), before, "one undo step");
}

fn drawn(tool: Tool, at: [Vec2; 2]) -> AppState {
    let mut c = AppState::default();
    c.load(Document::new());
    c.set_tool(tool);
    for p in at {
        c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
    }
    c.set_tool(Tool::Select);
    c
}

fn line() -> AppState {
    let mut c = drawn(Tool::Line, [Vec2::new(-20.0, -10.0), Vec2::new(20.0, 10.0)]);
    c.select_all();
    c
}

fn calibrating() -> (AppState, egui::Context) {
    let mut c = AppState::default();
    c.load(Document::new());
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="100mm" viewBox="0 0 100 100"><line x1="0" y1="50" x2="10" y2="50" stroke="black"/></svg>"#;
    let (cmd, _) = locus_import::reference_command(c.document(), "plan.svg", svg).unwrap();
    c.apply(&cmd).unwrap();
    c.rebuild();
    c.set_modify(Modify::Calibrate);
    let layer = c.document().layers().iter().map(|l| *l.0).next_back();
    c.tools.calibrate.layer = layer;
    c.tools.calibrate.a = Some(Vec2::new(0.0, 50.0));
    c.tools.calibrate.b = Some(Vec2::new(10.0, 50.0));
    c.tools.calibrate.distance = "10.5".to_owned();
    (c, egui::Context::default())
}

#[test]
fn enter_in_real_distance_calibrates() {
    let (mut c, ctx) = calibrating();
    let before = held(&c);
    type_in(&mut c, &ctx, "10.5", "20");
    press(&mut c, &ctx, Key::Enter);
    assert_eq!(c.tool(), Tool::Select);
    assert!(c.modify().is_none());
    applied_once(&mut c, &before);
}

#[test]
fn a_refused_distance_keeps_the_field() {
    let (mut c, ctx) = calibrating();
    let before = held(&c);
    type_in(&mut c, &ctx, "10.5", "zz");
    press(&mut c, &ctx, Key::Enter);
    frame(&mut c, &ctx, Vec::new());
    assert_eq!(c.modify(), Some(Modify::Calibrate));
    assert!(c.doc.notice.is_some());
    assert_eq!(held(&c), before);
    assert_eq!(c.tools.calibrate.distance, "zz");
    assert!(ctx.memory(|m| m.focused()).is_some(), "still in the field");
}

#[test]
fn enter_in_a_pattern_field_applies_it() {
    let mut c = line();
    let ctx = egui::Context::default();
    c.set_modify(Modify::Pattern(false));
    c.tools.pattern.count1 = "4".to_owned();
    let before = held(&c);
    type_in(&mut c, &ctx, "4", "5");
    press(&mut c, &ctx, Key::Enter);
    assert!(c.modify().is_none());
    applied_once(&mut c, &before);
}

#[test]
fn tab_moves_between_pattern_fields_without_applying() {
    let mut c = line();
    let ctx = egui::Context::default();
    c.set_modify(Modify::Pattern(false));
    c.tools.pattern.count1 = "4".to_owned();
    let before = held(&c);
    type_in(&mut c, &ctx, "4", "5");
    let first = ctx.memory(|m| m.focused());
    press(&mut c, &ctx, Key::Tab);
    assert_ne!(ctx.memory(|m| m.focused()), first);
    assert_eq!(held(&c), before);
    assert_eq!(c.tools.pattern.count1, "5");
}

#[test]
fn enter_in_a_pattern_on_path_field_applies_it() {
    let mut c = drawn(Tool::Line, [Vec2::new(0.0, 0.0), Vec2::new(200.0, 0.0)]);
    c.set_tool(Tool::Circle);
    for p in [Vec2::new(-80.0, 40.0), Vec2::new(-70.0, 40.0)] {
        c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
    }
    c.set_tool(Tool::Select);
    let of = |c: &AppState, line: bool| {
        c.document()
            .entities()
            .iter()
            .find(|(_, e)| match e.geom {
                locus_doc::Geom::Line { .. } => line,
                locus_doc::Geom::Circle { .. } => !line,
                _ => false,
            })
            .map(|(id, _)| id)
            .unwrap()
    };
    let (path, circle) = (of(&c, true), of(&c, false));
    c.selection.items.set_all([circle]);
    c.set_modify(Modify::PatternOnPath);
    c.pick_pattern_path(path, false);
    c.tools.path_pattern.count = "4".to_owned();
    let before = held(&c);
    let ctx = egui::Context::default();
    type_in(&mut c, &ctx, "4", "5");
    press(&mut c, &ctx, Key::Enter);
    assert!(c.modify().is_none());
    applied_once(&mut c, &before);
}

#[test]
fn enter_in_a_move_rotate_or_scale_field_applies_it() {
    for (mode, shown, typed) in [
        (TransformMode::Move, "0.0", "12"),
        (TransformMode::Rotate, "0", "30"),
        (TransformMode::Scale, "1.00", "2"),
    ] {
        let mut c = line();
        let ctx = egui::Context::default();
        c.set_modify(Modify::Transform(mode));
        let before = held(&c);
        type_in(&mut c, &ctx, shown, typed);
        press(&mut c, &ctx, Key::Enter);
        assert!(c.modify().is_none(), "{mode:?}");
        applied_once(&mut c, &before);
    }
}

#[test]
fn enter_in_a_fillet_or_offset_field_applies_once() {
    let mut c = drawn(
        Tool::RectCorner,
        [Vec2::new(-20.0, -10.0), Vec2::new(20.0, 10.0)],
    );
    let ctx = egui::Context::default();
    c.set_modify(Modify::Fillet);
    let corner = c
        .document()
        .entities()
        .iter()
        .find(|(id, _)| c.document().point_pos(*id) == Some(Vec2::new(-20.0, -10.0)))
        .map(|(id, _)| id)
        .unwrap();
    let ends: Vec<_> = c
        .document()
        .entities()
        .iter()
        .filter(|(_, e)| e.geom.point_refs().contains(&corner))
        .filter(|(_, e)| matches!(e.geom, locus_doc::Geom::Line { .. }))
        .map(|(id, _)| id)
        .collect();
    if ends.len() == 2 {
        c.tools.corner_pick = Some((ends[0], ends[1]));
        c.tools.corner.text.radius = "3.5".to_owned();
        let before = held(&c);
        type_in(&mut c, &ctx, "3.5", "4");
        press(&mut c, &ctx, Key::Enter);
        applied_once(&mut c, &before);
    } else {
        panic!("corner lines: {ends:?}");
    }
}
