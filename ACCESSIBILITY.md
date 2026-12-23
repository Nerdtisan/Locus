# Accessibility

We want Locus to be usable with a screen reader, by voice, from the keyboard, and with low
vision. **WCAG 2.2 AA is our target. Locus has not been evaluated against it, and we don't
claim to meet it.** The work is tracked in [#642](https://github.com/Nerdtisan/Locus/issues/642).

## What has been done

- On Windows, Locus describes its menus, buttons, fields and dialogs to the system
  (through [AccessKit](https://accesskit.dev) and UI Automation).
- The same support is built into the macOS app. It has not been tried with VoiceOver.
- The right-click menu opens from the keyboard (Shift+F10 or the Menu key).
- The font list in the Text dialog works from the keyboard, including resizing it.
- Whatever has the keyboard focus has a **2 px ring** in the focus colour, the same in every
  pane, the toolbar, the view bar and the windows. The pane it is in keeps a thin outline, and
  Tab **scrolls** to a control that is out of sight. The drawing area shows the pane outline
  instead of a ring. With nothing focused, the pane keys start from the drawing.
- Ctrl+F6 and Ctrl+Shift+F6 move the keyboard focus to the next and previous pane. Each pane
  is named, and Tab goes on into it.
  While a pane has the focus, plain letter keys (such as tool shortcuts) go to the pane;
  click the drawing area, or press Tab into a control, to use them again.
- With the drawing area focused (Ctrl+F6 to its pane, then Tab): the arrow keys pan the view
  (Shift goes further), + and - zoom, and ] and [ select the next and previous object.
  With something selected the arrows move it instead (1 mm, Shift 10 mm); Alt+arrows always
  pan. Enter opens the Move values and Esc clears the selection.
- Ctrl+] and Ctrl+[ select the next and previous point of the selected object; the status line
  says which ("Point 3 of 8: x, y"); it is marked as a polite live region, but **no screen
  reader has been tried on it yet**. With a point selected,
  the Inspector's X and Y boxes move it, as dragging would.
- The Browser has an **Objects** list, closed by default because it gets long quickly (the heading
  reads "Objects, 12", with whether it is open or closed, and egui remembers the choice): every
  object in the drawing as a named row ("Line 6, 100.000 mm, Layer 1"), grouped by layer. Pressing
  a row selects that object. Picking in the drawing area never opens the list; once open it shows
  what the drawing area selects. The drawing area itself carries a one-sentence
  description ("12 objects, 3 closed regions, fully constrained, 240 mm by 160 mm"), and the
  status bar says what is selected in words. **No screen reader has been tried on any of this.**
- **Ctrl+Shift+L** (View ▸ Go to Objects list, also in Search) goes straight to the Objects
  list from the drawing or any pane, showing the Browser and opening the section if need be. A
  shape half drawn stays as it is, and **Esc** in the list goes back to the drawing without
  cancelling it. It does nothing while a message is open. In a browser the chord may be taken by
  the browser (Edge's paste and go) or by an extension (a password manager's autofill); use the menu or Search.
- The Objects list is **one Tab stop**. Tab goes to the row you were last on, else the selected one,
  else the first; Tab and Shift+Tab leave it. Inside it, Up and Down, Page Up and Page Down, Home and
  End go through every object, scrolling as they go, and don't move the drawing. Enter or Space selects
  the row; with Ctrl or Shift it adds or removes it. Moving alone selects nothing. Delete or Backspace deletes what is selected, as in
  the drawing area, also right after clicking a row; it never deletes a row that is only current. If the row you were
  on is deleted or scrolled away, no other row takes its place until you press an arrow. Layer headings
  are text, not controls; each row's name ends with its layer. The list tells the system its size, each
  row's place in it and the current row. **Tested by automated tests only: not yet with a screen reader,
  so what is spoken is unknown.** A screen reader's own browse or object navigation still finds only the
  rows on screen: use the keys above. The macOS support we use doesn't pass on the list's size, so
  VoiceOver is not expected to say it.
- The status bar's message line is a polite live region, and the things you do through the
  keyboard say what happened there: **undo and redo** ("Undid Delete. 2 more to undo"), **save**
  and **export** ("Saved", "Exported SVG"), and problems the app reports. A dialog that
  tells you something or asks something short (an error, a plugin message, Delete layer, Unsaved changes,
  the MCP questions) is drawn **inside Locus** as a modal, because a screen reader can't read a second
  window (eframe gives only the main window an accessibility tree). It is a named dialog, opens with the
  keyboard on its safe button (OK or Cancel, never an approval), its message is an assertive live region and
  the safe button's description, Tab stays inside, Esc cancels, and closing it returns the keyboard to where
  it was. **Known gap:** forms (Export, Preferences, Pattern, Text...) are still windows of their own and
  can't yet be read by a screen reader ([#816](https://github.com/Nerdtisan/Locus/issues/816)). A message said twice in a row (Save, Save) gets a trailing space in its
  accessible name only. A text label's spoken name is its *value* (not its label), so these live
  regions set the value; NVDA first heard only the visible words (selection names, repeats and the error text
  never arrived). Objects-list rows are list items that are selected or not (not checkboxes); picking one
  is said by the row, and the status bar stays quiet for that change. **Fixes found by an NVDA run on
  2026-12-22; being re-checked.**
- Icon-only controls are named: each layer row's lock, eye, export (on or off) and operation chip ("Layer 1: locked"), the ribbon group menus ("Create group"), Search and the shortcut map (no padding spaces, no bare "?"), and the colour swatches in machine profiles, brushes and gradients. **Not yet heard in a screen reader.**
- The canvas's own colours (hover, selection, constraint badges, box selection, move handles, region
  tints) are at least 3.2:1 against the canvas in Light and Dark, and 4.7:1 in high contrast, where the
  canvas now goes pure white or black too; a test holds them to it. Your layer and object colours are
  yours and are not changed. Selection no longer relies on colour: a hovered curve is slightly thicker
  (2.4 pt), a selected one is twice as thick as an ordinary one (3.2 pt) with a casing and a halo.
  With more than 400 items selected the halo and casing are left out for speed; the thicker line stays.
- A gradient's handles (start and end, or centre and edge) can be typed in the Inspector, in percent
  of the shape's box.

## Known limitations

- **Linux has no screen reader support yet.** AccessKit's Linux adapter is switched off
  until its dependencies are maintained again ([#761](https://github.com/Nerdtisan/Locus/issues/761)).
- **The web version has no screen reader support.**
- **You can't start a shape from the keyboard alone.** Selecting and editing work without the
  mouse; the first point of a new shape still needs a click ([#798](https://github.com/Nerdtisan/Locus/issues/798)).
  The drawing area is described and the Objects list names what is drawn, but both are untested
  with a screen reader.
- **Some controls have no name yet**, especially icon-only buttons and colour swatches.
- Panes in their own windows are not part of the Ctrl+F6 cycle.
- The light and dark themes have automated contrast tests against WCAG 2.2 AA (4.5:1 for
  text, 3:1 for control edges), but the colours of the drawing area itself (selection,
  handles, snap marks) are not checked yet.
- **High contrast** (Preferences > Contrast) switches to stronger colours: text at 7:1, control
  edges and the focus ring at 4.5:1 and 2 px wide, in both light and dark. On desktop the
  choices are Normal (default) and High: Locus does not read the system's setting yet (#782).
  In the browser there is also System, which follows your browser's setting. The drawing area
  keeps its own colours for now.
- **Reduce motion** (Preferences > Reduce motion) turns off the easing of menus, panels,
  hover and scrolling. On desktop the choices are Off (default) and On: Locus does not read
  the system's setting yet (#782). In the browser there is also System, which follows your
  browser's setting.
- **What a screen reader says has not been checked for the new canvas keys.** The status line for
  point stepping is a live region and the focus outline was seen on screen, but whether
  Narrator or NVDA speak it is untested.
- Changes such as errors, undo or a finished export are not announced.

## What has been tested

Automated tests cover some keyboard behaviour. On Windows we check what UI Automation
reports. Narrator, NVDA, JAWS, Voice Access, Dragon, VoiceOver and Orca have **not** been
tested systematically. This section will name each one as it is tried.

## Reporting a problem

Open an [issue](https://github.com/Nerdtisan/Locus/issues/new) and say what you tried to do,
what happened, and what you use (system, and any assistive technology, if you want to say).
You don't need to tell us about a disability, and you don't need to attach screenshots.
We treat something that stops you using Locus as a bug.

## For contributors

A change to the interface, whether made by a person or a coding agent, should:

- give every new control a name that says what it does,
- work from the keyboard, with the focus visible,
- not use colour as the only way to tell things apart,
- come with a test where the behaviour can be tested.

## Who looks after this

The Locus maintainers, on GitHub at [Nerdtisan/Locus](https://github.com/Nerdtisan/Locus).
