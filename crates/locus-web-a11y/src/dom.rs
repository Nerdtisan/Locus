// SPDX-License-Identifier: AGPL-3.0-or-later

//! The page side: the button, the hidden elements, and the events that come
//! back. Switched off, the button is all there is: no egui plugin, no tree,
//! no listeners on anything else.
//!
//! Names come from drawings, so they are only ever written with `textContent`
//! and `setAttribute`, which cannot make an element out of them.

use crate::mirror::{Edit, Mirror};
use egui::accesskit::{Action, ActionRequest, NodeId, TreeId};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{Document, Element, EventTarget, HtmlElement};

/// Where the choice is remembered, on this device.
const STORED: &str = "locus.screen-reader";
/// Clicks waiting for egui. A screen reader user cannot get near this.
const QUEUE: usize = 64;

const ENABLE: &str = "Enable screen reader support";
const DISABLE: &str = "Disable screen reader support";

/// Out of sight but in the accessibility tree; the button comes into view
/// while it has the keyboard's focus.
const STYLE: &str = "\
.locus-ax-hidden{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap;margin:0;padding:0;border:0}\
.locus-ax-hidden:focus-visible,#locus-ax-switch.locus-ax-hidden:focus{position:fixed;top:8px;left:8px;width:auto;height:auto;clip-path:none;padding:8px 12px;border:2px solid #4a9eff;background:#1b1b1b;color:#fff;font:14px system-ui,sans-serif;z-index:10}";

type Listener = (
    EventTarget,
    &'static str,
    Closure<dyn FnMut(web_sys::Event)>,
);

#[derive(Default)]
struct State {
    on: bool,
    canvas: String,
    mirror: Mirror,
    elements: HashMap<u64, Element>,
    /// The copy's container and the two live regions, while on.
    root: Option<Element>,
    polite: Option<Element>,
    urgent: Option<Element>,
    listeners: Vec<Listener>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    /// Apart from `STATE`: a page event can arrive while that is borrowed
    /// (removing the focused element raises one there and then).
    static ASKED: RefCell<VecDeque<(u64, Action)>> = const { RefCell::new(VecDeque::new()) };
}

fn document() -> Option<Document> {
    web_sys::window()?.document()
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn element(document: &Document, tag: &str, id: &str) -> Result<Element, JsValue> {
    let e = document.create_element(tag)?;
    e.set_attribute("id", id)?;
    Ok(e)
}

fn focus_quietly(e: &Element) {
    if let Some(e) = e.dyn_ref::<HtmlElement>() {
        let options = web_sys::FocusOptions::new();
        options.set_prevent_scroll(true);
        let _ = e.focus_with_options(&options);
    }
}

/// Add the "Enable screen reader support" button for the canvas with this id,
/// and switch on at once if this device chose it before.
///
/// The first Tab reaches the button and the second the app, which keeps Tab
/// from then on. The button takes no room until it is focused, so a click on
/// the canvas does what it did.
pub fn install(ctx: &egui::Context, canvas: &str) {
    if let Err(e) = try_install(ctx, canvas) {
        web_sys::console::warn_2(&"locus: no screen reader button".into(), &e);
    }
}

fn try_install(ctx: &egui::Context, canvas: &str) -> Result<(), JsValue> {
    let document = document().ok_or("no document")?;
    let body = document.body().ok_or("no body")?;
    let style = element(&document, "style", "locus-ax-style")?;
    style.set_text_content(Some(STYLE));
    body.append_child(&style)?;
    let button = element(&document, "button", "locus-ax-switch")?;
    button.set_attribute("type", "button")?;
    button.set_attribute("class", "locus-ax-hidden")?;
    button.set_text_content(Some(ENABLE));
    // First in the page, so it is read first and Tab goes from it to the app.
    body.insert_before(&button, body.first_child().as_ref())?;
    STATE.with_borrow_mut(|s| canvas.clone_into(&mut s.canvas));

    let click = {
        let ctx = ctx.clone();
        let button = button.clone();
        Closure::<dyn FnMut()>::new(move || {
            let on = !STATE.with_borrow(|s| s.on);
            set(&ctx, &button, on);
            // Blocked storage: the choice lasts for this visit.
            if let Some(storage) = storage() {
                let _ = if on {
                    storage.set_item(STORED, "on")
                } else {
                    storage.remove_item(STORED)
                };
            }
            if on {
                let canvas = STATE.with_borrow(|s| s.canvas.clone());
                if let Some(c) = self::document().and_then(|d| d.get_element_by_id(&canvas)) {
                    focus_quietly(&c);
                }
            }
        })
    };
    button.add_event_listener_with_callback("click", click.as_ref().unchecked_ref())?;
    // The button lives as long as the page.
    click.forget();
    first_tab(&button)?;

    if storage()
        .and_then(|s| s.get_item(STORED).ok().flatten())
        .as_deref()
        == Some("on")
    {
        set(ctx, &button, true);
    }
    Ok(())
}

/// eframe focuses the app as it loads and takes Tab there, so page order alone
/// never reaches the button. Hand it the first Tab, unless a click or another
/// key came before it.
fn first_tab(button: &Element) -> Result<(), JsValue> {
    let window = web_sys::window().ok_or("no window")?;
    let button = button.clone();
    let mut armed = true;
    let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
        if !armed {
            return;
        }
        let Some(key) = ev.dyn_ref::<web_sys::KeyboardEvent>() else {
            armed = false;
            return;
        };
        // Holding a modifier down is not yet a key press.
        if matches!(key.key().as_str(), "Shift" | "Control" | "Alt" | "Meta") {
            return;
        }
        armed = false;
        let plain = !(key.shift_key() || key.ctrl_key() || key.alt_key() || key.meta_key());
        if key.key() == "Tab" && plain {
            ev.prevent_default();
            ev.stop_propagation();
            focus_quietly(&button);
        }
    });
    for event in ["keydown", "pointerdown"] {
        // Capture, to come before eframe's own listeners.
        window.add_event_listener_with_callback_and_bool(
            event,
            closure.as_ref().unchecked_ref(),
            true,
        )?;
    }
    closure.forget();
    Ok(())
}

fn set(ctx: &egui::Context, button: &Element, on: bool) {
    let done = if on { turn_on(ctx) } else { turn_off(ctx) };
    if let Err(e) = done {
        web_sys::console::warn_2(&"locus: screen reader support".into(), &e);
        return;
    }
    button.set_text_content(Some(if on { DISABLE } else { ENABLE }));
    ctx.request_repaint();
}

fn turn_on(ctx: &egui::Context) -> Result<(), JsValue> {
    let document = document().ok_or("no document")?;
    let body = document.body().ok_or("no body")?;
    let canvas_id = STATE.with_borrow(|s| s.canvas.clone());
    let canvas = document.get_element_by_id(&canvas_id).ok_or("no canvas")?;

    let hidden = |tag: &str, id: &str| -> Result<Element, JsValue> {
        let e = element(&document, tag, id)?;
        e.set_attribute("class", "locus-ax-hidden")?;
        body.append_child(&e)?;
        Ok(e)
    };
    let root = hidden("div", "locus-ax-root")?;
    // Made now and left in place: a region added along with its first message
    // is often not read out.
    let polite = hidden("div", "locus-ax-polite")?;
    polite.set_attribute("aria-live", "polite")?;
    let urgent = hidden("div", "locus-ax-urgent")?;
    urgent.set_attribute("aria-live", "assertive")?;

    canvas.set_attribute("role", "application")?;
    canvas.set_attribute("aria-label", "Locus")?;
    canvas.set_attribute("aria-owns", "locus-ax-root")?;

    let mut listeners = Vec::new();
    for (event, action) in [("click", Action::Click), ("focusin", Action::Focus)] {
        let ctx = ctx.clone();
        let canvas = canvas.clone();
        let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
            let id = ev
                .target()
                .and_then(|t| t.dyn_into::<Element>().ok())
                .and_then(|e| e.id().strip_prefix("locus-ax-")?.parse::<u64>().ok());
            let Some(id) = id else { return };
            // Focus on what the page was just told has it asks for nothing:
            // it is a reader following the app, not the person moving.
            // (`STATE` is borrowed while the copy is being edited.)
            let echo = action == Action::Focus
                && STATE.with(|s| s.try_borrow().is_ok_and(|s| s.mirror.is_focus(id)));
            if !echo {
                ASKED.with_borrow_mut(|q| {
                    if q.len() < QUEUE {
                        q.push_back((id, action));
                    }
                });
            }
            // eframe takes keys from the canvas, so the focus goes back there;
            // `aria-activedescendant` then points at the element.
            if action == Action::Focus {
                focus_quietly(&canvas);
            }
            ctx.request_repaint();
        });
        let target: EventTarget = root.clone().into();
        target.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref())?;
        listeners.push((target, event, closure));
    }

    STATE.with_borrow_mut(|s| {
        s.on = true;
        s.mirror = Mirror::default();
        s.root = Some(root);
        s.polite = Some(polite);
        s.urgent = Some(urgent);
        s.listeners = listeners;
    });
    // egui adds a plugin of one type once, and has no way to take it out:
    // switched off it does nothing.
    ctx.add_plugin(Copy);
    ctx.enable_accesskit();
    Ok(())
}

fn turn_off(ctx: &egui::Context) -> Result<(), JsValue> {
    ctx.disable_accesskit();
    let (canvas, listeners, gone) = STATE.with_borrow_mut(|s| {
        s.on = false;
        s.mirror = Mirror::default();
        s.elements.clear();
        (
            s.canvas.clone(),
            std::mem::take(&mut s.listeners),
            [s.root.take(), s.polite.take(), s.urgent.take()],
        )
    });
    for (target, event, closure) in &listeners {
        target.remove_event_listener_with_callback(event, closure.as_ref().unchecked_ref())?;
    }
    ASKED.with_borrow_mut(VecDeque::clear);
    for e in gone.into_iter().flatten() {
        e.remove();
    }
    if let Some(canvas) = document().and_then(|d| d.get_element_by_id(&canvas)) {
        for name in ["role", "aria-label", "aria-owns", "aria-activedescendant"] {
            canvas.remove_attribute(name)?;
        }
    }
    Ok(())
}

struct Copy;

impl egui::Plugin for Copy {
    fn debug_name(&self) -> &'static str {
        "locus-web-a11y"
    }

    fn input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        let asked: Vec<_> = ASKED.with_borrow_mut(|q| q.drain(..).collect());
        if asked.is_empty() {
            return;
        }
        STATE.with_borrow(|s| {
            for (id, action) in asked {
                // Only what the copy shows now.
                if s.on && s.mirror.contains(id) {
                    input
                        .events
                        .push(egui::Event::AccessKitActionRequest(ActionRequest {
                            action,
                            target_tree: TreeId::ROOT,
                            target_node: NodeId(id),
                            data: None,
                        }));
                }
            }
        });
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        let Some(update) = &output.platform_output.accesskit_update else {
            return;
        };
        STATE.with_borrow_mut(|s| {
            if !s.on {
                return;
            }
            for edit in s.mirror.update(update) {
                // A failed edit leaves that element stale; the rest go on.
                if let Err(e) = apply(s, edit) {
                    web_sys::console::warn_2(&"locus: screen reader copy".into(), &e);
                }
            }
        });
    }
}

fn create(s: &mut State, id: u64) -> Result<Element, JsValue> {
    let document = document().ok_or("no document")?;
    let e = element(&document, "div", &format!("locus-ax-{id}"))?;
    e.set_attribute("tabindex", "-1")?;
    s.elements.insert(id, e.clone());
    Ok(e)
}

/// Put `children` into `parent` in order, moving only what is out of place: a
/// reader's position is lost when an element is taken out and put back.
fn place(s: &State, parent: &Element, children: &[u64]) -> Result<(), JsValue> {
    let now = parent.child_nodes();
    let wanted = children.iter().filter_map(|id| s.elements.get(id));
    for (index, child) in (0_u32..).zip(wanted) {
        let there = now.item(index);
        if there.as_ref() != Some(child.as_ref()) {
            parent.insert_before(child, there.as_ref())?;
        }
    }
    Ok(())
}

fn apply(s: &mut State, edit: Edit) -> Result<(), JsValue> {
    match edit {
        Edit::Create(id) => {
            create(s, id)?;
        }
        Edit::Replace(id) => {
            if let Some(old) = s.elements.remove(&id) {
                let new = create(s, id)?;
                if let Some(parent) = old.parent_node() {
                    parent.replace_child(&new, &old)?;
                }
            }
        }
        Edit::Attribute { id, name, value } => {
            if let Some(e) = s.elements.get(&id) {
                match value {
                    Some(v) => e.set_attribute(name, &v)?,
                    None => e.remove_attribute(name)?,
                }
            }
        }
        Edit::Text { id, text } => {
            if let Some(e) = s.elements.get(&id) {
                e.set_text_content(Some(&text));
            }
        }
        Edit::Children { parent, children } => {
            let parent = match parent {
                Some(id) => s.elements.get(&id),
                None => s.root.as_ref(),
            };
            if let Some(parent) = parent.cloned() {
                place(s, &parent, &children)?;
            }
        }
        Edit::Remove(id) => {
            if let Some(e) = s.elements.remove(&id) {
                e.remove();
            }
        }
        Edit::Focus(id) => {
            if let Some(canvas) = document().and_then(|d| d.get_element_by_id(&s.canvas)) {
                match id {
                    Some(id) => {
                        canvas.set_attribute("aria-activedescendant", &format!("locus-ax-{id}"))?
                    }
                    None => canvas.remove_attribute("aria-activedescendant")?,
                }
            }
        }
        Edit::Announce { urgent, text } => {
            let region = if urgent { &s.urgent } else { &s.polite };
            if let Some(region) = region {
                region.set_text_content(Some(&text));
            }
        }
    }
    Ok(())
}
