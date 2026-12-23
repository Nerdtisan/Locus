// SPDX-License-Identifier: AGPL-3.0-or-later

//! The checks. Each is one line of the report; the report goes to
//! `window.locusA11yReport`, which `run.js` waits for.

use std::cell::Cell;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Document, Element, HtmlElement};

const NAME: &str = "<img src=x onerror=\"window.locusPwned=1\">";
const CANVAS: &str = "test_canvas";

#[derive(Default)]
struct App {
    cuts: Cell<u32>,
    saved: Cell<bool>,
    rows: Cell<usize>,
    /// Requests for the focus that reached egui.
    asked: Cell<u32>,
}

struct Report {
    lines: Vec<String>,
    failed: u32,
    total: u32,
}

impl Report {
    fn check(&mut self, ok: bool, what: &str) {
        self.total += 1;
        if !ok {
            self.failed += 1;
        }
        self.lines.push(format!(
            "{} screen reader: {what}",
            if ok { "PASS" } else { "FAIL" }
        ));
    }
}

/// One pass of the app, with egui's plugins around it as eframe would have.
fn frame(ctx: &egui::Context, app: &App) -> egui::FullOutput {
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let asked = ui.input(|i| {
            i.events
                .iter()
                .filter(|e| {
                    matches!(e, egui::Event::AccessKitActionRequest(r)
                        if r.action == egui::accesskit::Action::Focus)
                })
                .count()
        });
        app.asked
            .set(app.asked.get() + u32::try_from(asked).unwrap_or(0));
        if ui.button("Cut").clicked() {
            app.cuts.set(app.cuts.get() + 1);
        }
        let _ = ui.button(NAME);
        let said = if app.saved.get() { "Saved" } else { "Ready" };
        let label = ui.label(said);
        ui.ctx().accesskit_node_builder(label.id, |n| {
            n.set_live(egui::accesskit::Live::Polite);
        });
        for row in 0..app.rows.get() {
            let _ = ui.button(format!("Row {row}"));
        }
    });
    out.textures_delta.clear();
    out
}

fn document() -> Option<Document> {
    web_sys::window()?.document()
}

fn by_id(id: &str) -> Option<Element> {
    document()?.get_element_by_id(id)
}

/// The copied element with this name.
fn named(name: &str) -> Option<HtmlElement> {
    let all = document()?
        .query_selector_all("#locus-ax-root [aria-label]")
        .ok()?;
    (0..all.length())
        .filter_map(|i| all.item(i)?.dyn_into::<HtmlElement>().ok())
        .find(|e| e.get_attribute("aria-label").as_deref() == Some(name))
}

fn attribute(id: &str, name: &str) -> Option<String> {
    by_id(id)?.get_attribute(name)
}

fn stored() -> Option<String> {
    web_sys::window()?
        .local_storage()
        .ok()??
        .get_item("locus.screen-reader")
        .ok()?
}

fn now() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map_or(0.0, |p| p.now())
}

/// Press Tab on `target`; false when a listener took the key.
fn tab(target: &HtmlElement) -> Option<bool> {
    key(target, "Tab", false)
}

fn key(target: &HtmlElement, name: &str, shift: bool) -> Option<bool> {
    let init = web_sys::KeyboardEventInit::new();
    init.set_key(name);
    init.set_shift_key(shift);
    init.set_bubbles(true);
    init.set_cancelable(true);
    let event = web_sys::KeyboardEvent::new_with_keyboard_event_init_dict("keydown", &init).ok()?;
    target.dispatch_event(&event).ok()
}

fn switch() -> Option<HtmlElement> {
    by_id("locus-ax-switch")?.dyn_into().ok()
}

fn checks(r: &mut Report) -> Option<()> {
    let document = document()?;
    let canvas: HtmlElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
    canvas.set_id(CANVAS);
    canvas.set_tab_index(0);
    document.body()?.append_child(&canvas).ok()?;
    if let Some(s) = web_sys::window()?.local_storage().ok()? {
        let _ = s.remove_item("locus.screen-reader");
    }

    let ctx = egui::Context::default();
    let app = App::default();
    locus_web_a11y::install(&ctx, CANVAS);
    let button = switch()?;
    frame(&ctx, &app);
    r.check(
        by_id("locus-ax-root").is_none() && canvas.get_attribute("role").is_none(),
        "off: only the button is there",
    );
    r.check(
        canvas
            .owner_document()
            .and_then(|d| d.body())
            .and_then(|b| b.first_element_child())
            .is_some_and(|b| b.id() == "locus-ax-switch"),
        "off: the button is first in the page",
    );
    canvas.focus().ok()?;
    let first = tab(&canvas)?;
    r.check(
        !first
            && document
                .active_element()
                .is_some_and(|e| e.id() == "locus-ax-switch"),
        "the first Tab goes to the button",
    );
    canvas.focus().ok()?;
    let second = tab(&canvas)?;
    r.check(
        second && document.active_element().is_some_and(|e| e.id() == CANVAS),
        "later Tabs are left to the app",
    );
    let hidden = button.offset_width() <= 1;
    button.focus().ok()?;
    r.check(
        hidden && button.offset_width() > 100,
        "the button shows when it has the keyboard focus",
    );

    button.click();
    r.check(
        stored().as_deref() == Some("on"),
        "the choice is remembered",
    );
    r.check(
        document.active_element().as_ref() == Some(canvas.as_ref()),
        "switching on puts the focus on the app",
    );
    frame(&ctx, &app);
    r.check(
        canvas.get_attribute("role").as_deref() == Some("application")
            && canvas.get_attribute("aria-owns").as_deref() == Some("locus-ax-root"),
        "on: the canvas owns the copy",
    );
    let cut = named("Cut");
    r.check(
        cut.as_ref()
            .and_then(|e| e.get_attribute("role"))
            .as_deref()
            == Some("button"),
        "a button has its name and role",
    );
    let root = by_id("locus-ax-root")?;
    r.check(
        named(NAME).is_some() && root.query_selector("img").ok()?.is_none(),
        "a name that looks like HTML stays text",
    );
    r.check(
        root.text_content().is_some_and(|t| t.contains("Ready")),
        "a label's words are there",
    );

    let cut = cut?;
    frame(&ctx, &app);
    r.check(
        named("Cut").is_some_and(|again| again.is_same_node(Some(&cut))),
        "an unchanged element is not rebuilt",
    );

    cut.click();
    frame(&ctx, &app);
    r.check(
        app.cuts.get() == 1,
        "a click on the copy clicks the app's button",
    );

    cut.focus().ok()?;
    r.check(
        document.active_element().as_ref() == Some(canvas.as_ref()),
        "focusing the copy hands the focus back to the app",
    );
    frame(&ctx, &app);
    r.check(
        canvas.get_attribute("aria-activedescendant") == Some(cut.id()),
        "egui's focus is followed",
    );
    let asked = app.asked.get();
    cut.focus().ok()?;
    frame(&ctx, &app);
    r.check(
        asked == 1 && app.asked.get() == asked,
        "focusing what already has the focus asks for nothing",
    );

    app.saved.set(true);
    frame(&ctx, &app);
    r.check(
        by_id("locus-ax-polite")
            .and_then(|e| e.text_content())
            .as_deref()
            == Some("Saved"),
        "a live region's change is announced",
    );

    app.rows.set(5_000);
    frame(&ctx, &app);
    let count = root.query_selector_all("[id^=locus-ax-]").ok()?.length();
    r.check(
        count <= 3_001
            && root
                .text_content()
                .is_some_and(|t| t.contains("more items are not listed")),
        "a very large tree is cut short and says so",
    );
    // Timings for the report; egui's own pass is in both.
    let median = |f: &dyn Fn()| {
        let mut all: Vec<f64> = (0..15)
            .map(|_| {
                let t = now();
                f();
                now() - t
            })
            .collect();
        all.sort_by(f64::total_cmp);
        all[all.len() / 2]
    };
    for rows in [300, 3_000] {
        app.rows.set(rows);
        frame(&ctx, &app);
        let on = median(&|| {
            frame(&ctx, &app);
        });
        let off_ctx = egui::Context::default();
        let off = median(&|| {
            frame(&off_ctx, &app);
        });
        r.lines.push(format!(
            "TIME screen reader: {rows} rows, median pass {on:.2} ms on, {off:.2} ms off (egui with no tree)"
        ));
    }
    app.rows.set(0);
    frame(&ctx, &app);

    let old = named("Cut")?;
    switch()?.click();
    frame(&ctx, &app);
    r.check(
        by_id("locus-ax-root").is_none()
            && by_id("locus-ax-polite").is_none()
            && attribute(CANVAS, "role").is_none()
            && attribute(CANVAS, "aria-activedescendant").is_none(),
        "off again: the copy is gone",
    );
    r.check(stored().is_none(), "off again: the choice is forgotten");
    let before = app.cuts.get();
    old.click();
    frame(&ctx, &app);
    r.check(
        app.cuts.get() == before,
        "off again: the old listeners are gone",
    );

    // A later visit with the choice stored.
    web_sys::window()?
        .local_storage()
        .ok()??
        .set_item("locus.screen-reader", "on")
        .ok()?;
    by_id("locus-ax-switch")?.remove();
    by_id("locus-ax-style")?.remove();
    let later = egui::Context::default();
    locus_web_a11y::install(&later, CANVAS);
    frame(&later, &app);
    r.check(
        named("Cut").is_some(),
        "a stored choice switches it on by itself",
    );
    switch()?.click();
    first_tab_checks(r, &canvas)?;
    canvas.remove();
    by_id("locus-ax-switch")?.remove();
    Some(())
}

/// What cancels the hand-over of the first Tab to the button. Each case starts
/// from a new install, as a page hands over once.
fn first_tab_checks(r: &mut Report, canvas: &HtmlElement) -> Option<()> {
    let fresh = || -> Option<()> {
        by_id("locus-ax-switch")?.remove();
        by_id("locus-ax-style")?.remove();
        locus_web_a11y::install(&egui::Context::default(), CANVAS);
        canvas.focus().ok()
    };

    fresh()?;
    r.check(!tab(canvas)?, "a new install hands over its first Tab");

    fresh()?;
    let held = key(canvas, "Shift", true)?;
    let back = key(canvas, "Tab", true)?;
    r.check(
        held && back && tab(canvas)?,
        "Shift+Tab cancels the hand-over",
    );

    for (pointer, name) in [
        ("mouse", "a click cancels the hand-over"),
        ("touch", "a touch cancels the hand-over"),
    ] {
        fresh()?;
        let init = web_sys::PointerEventInit::new();
        init.set_pointer_type(pointer);
        init.set_bubbles(true);
        let down = web_sys::PointerEvent::new_with_event_init_dict("pointerdown", &init).ok()?;
        canvas.dispatch_event(&down).ok()?;
        r.check(tab(canvas)?, name);
    }
    Some(())
}

pub(crate) fn run() {
    let mut r = Report {
        lines: Vec::new(),
        failed: 0,
        total: 0,
    };
    if checks(&mut r).is_none() {
        r.check(false, "the checks could not finish");
    }
    let verdict = if r.failed == 0 {
        format!("ALL PASS ({})", r.total)
    } else {
        format!("FAILED {} of {}", r.failed, r.total)
    };
    let report = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&report, &"verdict".into(), &JsValue::from_str(&verdict));
    let _ = js_sys::Reflect::set(
        &report,
        &"lines".into(),
        &JsValue::from_str(&r.lines.join("\n")),
    );
    if let Some(window) = web_sys::window() {
        let _ = js_sys::Reflect::set(&window, &"locusA11yReport".into(), &report);
    }
}
