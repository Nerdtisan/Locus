# How to build a window or a panel

For anything new in `locus-app`: use these, so windows stay alike (#517). The mockups
([M5](m5-mockup.html), [M6](m6-mockup.html)) and [ADR 0017](../adr/0017-fusion-style-ui.md) say how it
should look; this says what to call.

## Which kind of window

| What it is | Use |
|---|---|
| A canvas tool's settings (Offset, Move, Pattern…) | `views::canvas::dialog::command_dialog`, with its `footer` or `close_footer` |
| A message or a question: only text and buttons | `dialog::Dialog::new(title).short()`: drawn **inside Locus**, as a modal, on every system |
| Anything else that opens (a form, a manager) | `dialog::Dialog`: a real OS window on the desktop, in the page on the web |
| Something that stays beside the drawing | a pane (`layout::Tab`), which can be undocked |

Don't use `egui::Window`: it can't leave the main window.

**Short messages and questions are drawn inside Locus** (owner's decision, 2026-12-22). Reason: eframe
gives only the main window an accessibility tree, so a screen reader can't read any second window, and
a message must be heard. A `.short()` dialog is really modal (the app behind takes no clicks, shortcuts
or keys; Tab stays inside; Esc cancels), is a named dialog to a screen reader, starts the keyboard on the
safe button and gives it back when it closes, and scrolls its text (`dialog::body`) so the buttons stay
in view. It brings Locus to the front over a form window; when Locus isn't the program in use it only
flashes the taskbar button. Forms keep their own window until secondary windows can be read.

## Buttons and keys

- `dialog::footer(ui, confirm, cancel, kind, ok)` draws **Cancel** then the confirming button, at the right,
  and reads Enter and Esc. `ok` is `Err("why")` while it can't run; the reason shows on hover.
- `kind` is `Confirm::Primary` (Enter confirms) or `Confirm::Destructive` (Enter and Esc **cancel**, and
  confirming takes a click). Anything that deletes, discards, allows access or turns on a server is
  destructive. A delete prompt may also take the Delete key.
- A window with nothing to confirm calls `dialog::closes(ui)` and closes when it is true.
- A window with buttons of its own calls `dialog::keys(ui, kind, can)`.
- Neither takes a key while a field has the keyboard. A text field that edits something in place
  puts it back on Esc.

## Fields

- One labelled field: `theme::form_row(ui, label, |ui| …)`. It wraps, and in a narrow pane the label
  goes above. A block of many fields may use an `egui::Grid`.
- A length: keep millimetres, and call `.length(theme::units(ui))` on its `DragValue` (or
  `theme::length`). It shows and reads mm or inch. Never write `.suffix(" mm")`.
- A value committed as one undo step: `theme::number`. An expression: `theme::drag_text`.
- A list of presets (gradients, dashes, strokes): `theme::preset_grid`: a picture over a name, wrapping at the
  pane's width, with an optional right-click menu per cell. The gradient presets use it, with Update, Rename,
  Move earlier, Move later and Delete for your own. Draw the picture in the rectangle it gives you.
- A choice of a few: `theme::segmented` (it wraps). On/off: `theme::checkbox`, with a label.
  A colour: `theme::swatch`.

## Words and states

- A disabled control says why: `.on_disabled_hover_text(…)`, or on the `response` of `add_enabled_ui`.
- One name for one thing ("Whole path", not also "Whole chain"). Sentence case.
- Colours come from `ui.visuals()` or `theme::tokens(ui)`, so light and dark both work.
- Lines that may not fit go in `horizontal_wrapped`, or in a `form_row`.

## What the tests check, and what they don't

- `every_window_uses_the_shared_keys`: each `Dialog::new` calls `footer`, `keys` or `closes`, and no
  `egui::Window` is made outside `dialog.rs` and the web panes in `app.rs`. It reads the source, so it
  can't check button order or layout, and it says nothing about panes.
- `no_ui_string_has_a_run_of_spaces`, `every_ui_string_character_has_a_glyph`.
- Width tests (`the_inspector_fits_its_width`, `preferences_fit_their_minimum_width`): add one for a new
  window or pane. Nothing adds it for you, and nothing checks `form_row` or `.length` are used.
