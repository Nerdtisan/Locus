# ADR-0024: Screen readers on the web build and on Linux

- **Status:** Accepted
- **Date:** 2026-12-23
- **Spec:** `docs/SPEC.md §3` (web and Linux targets), §2 (dependency licences and advisories), §12.19
- **Issue:** Nerdtisan/Locus#642, Nerdtisan/Locus#761

## Context

Windows and macOS get screen reader support from eframe's `accesskit` feature. Two targets get none:

- **Web.** eframe 0.38 draws on a canvas and builds no accessibility tree there. Its `web_screen_reader`
  feature only reads events aloud with the browser's speech engine. That is not a screen reader tree.
- **Linux.** `third_party/accesskit_unix` is a shim that does nothing, because the real adapter depends on
  zbus 5, whose `zvariant`, `zvariant_derive` and `zbus_names` have unmaintained advisories
  (owner decision, 2026-12-16).

egui can still build the AccessKit tree on the web, and `egui::Plugin::output_hook` hands it to the app.
So a page can keep a hidden copy of the tree as ordinary HTML with ARIA roles, without patching eframe.

A correct tree is not the same as a person hearing it correctly. **Nothing here was tried with a screen
reader.** See "Still needs a real screen reader".

## Options

### Web

- **W1 — Our own hidden ARIA copy.** A plugin in `locus-app` (wasm only) that mirrors the tree into
  hidden elements, behind an "Enable screen reader support" button. No new crate, only more `web-sys`
  features. The throwaway prototype was about 250 lines and does the basics; a finished one is much more
  work (see "What the prototype does not do").
- **W2 — The `egui-web-accesskit` crate** (0.38.1, MIT OR Apache-2.0, by one author). A ready-made egui
  plugin for the same idea. Its README describes positioned elements, text editing, dialogs, lists and
  an opt-in mode. It is new (first published 2026-12-04, about 130 downloads) and about 6,500 lines.
  Its other dependencies are already in our tree. **Not built or measured:** it would be a new
  dependency, which needs the owner's approval. Only its README was read, plus a search of its source
  for `unsafe`, network calls and `inner_html` (none found).
- **W3 — eframe's `web_screen_reader`.** Speech output only. It does not help a person who already uses a
  screen reader: there is nothing to browse, and it would talk over their reader. Not measured.
- **W4 — Wait** for eframe to gain a web adapter.

### Linux

- **L1 — Keep the shim** until AccessKit moves to zbus 6 (#761).
- **L2 — Remove the shim now** and add three advisory ignores to `deny.toml`.
- **L3 — Patch `accesskit_unix` to zbus 6 ourselves.** That is a fork of an upstream crate to maintain.
  Not tried.

## Measurements

All in throwaway containers limited to 4 cores, from a scratch copy of `dev` (`ed9e5da`). Nothing from the
prototype is committed. Drawings were made up (rows of points, two rectangles).

### Web

`wasm-release` build; Chromium 156, headless, software GL. The browser's own accessibility tree was read
through the DevTools protocol.

| Check | Result |
|---|---|
| Tree with the copy **off** | 9 browser nodes: the page, eframe's own canvas and text box, and the enable button |
| Tree with the copy **on**, empty drawing | 560 browser nodes; every button, checkbox, radio, tab, spin button and combo box had a name. The one unnamed text box is eframe's own |
| Keyboard focus, off and on | `Tab` ×6 and `Shift+Tab` leave focus on the canvas either way |
| Shortcuts, off and on | `L` picks Line either way, once the canvas has been clicked. Before any click it does nothing either way |
| Following egui's focus | `aria-activedescendant` pointed at File, Edit, View as `Tab` moved |
| Acting from the copy | Activating a mirrored element picked the rectangle tool, toggled Snap, opened the File menu |
| Announcements | egui's live regions came through: tool prompts and "Undid Add line. Nothing more to undo" |
| Size | +10,572 bytes of wasm on 11.55 MB (+5.9 KB gzipped on 4.60 MB) |

Frame cost: median CPU time of one egui pass (painting not included), repainting every frame, Objects list
closed, at 4 cores.

| Points in the drawing | Copy off | Copy on |
|---|---|---|
| 0 | 1.2 ms | 1.4 ms |
| 2,000 | 1.6 ms | 2.0 ms |
| 10,000 | 3.6 ms | 4.2 ms |

Updating the page took a further 0.2 ms (median) with the copy on. With the Objects list open and the copy
on, the pass was 2.1 ms at 2,000 points and 4.1 ms at 10,000. With the copy off, egui builds no tree.

**Big Objects list.** Only the rows on screen exist: 12 of 2,000. The list draws only what is visible, so
a screen reader cannot read or count the whole list. The desktop build uses the same list code. Scrolling
it from a screen reader was not tested.

**Two role faults found.** Chromium drops `listitem` to a plain element when there is no `list` around it,
and egui's tree has no list node. Adding `role="list"` to the parent fixed it. Chromium also does not
report `aria-selected` on a `listitem`, so a selected row is not told apart. Rows need another mapping
(for example `listbox` with `option`).

**What the prototype does not do:** text entry, actions other than activate (set value, increment, scroll),
most roles, element positions (every element is 1 px and hidden, so touch exploration and magnifiers
cannot find anything), dialog focus handling.

### Linux

Native debug build with the shim line removed from the scratch copy, on Xvfb with D-Bus and AT-SPI,
software Vulkan, no window manager. The tree was read with `libatspi`, as Orca does.

| Check | Result |
|---|---|
| On the accessibility bus | Yes, as `locus` |
| Tree, empty drawing | 212 nodes; no interactive node without a name |
| Activate through AT-SPI | Picked the rectangle tool |
| Keyboard | `Tab` moved focus File, Edit, View, Plugins, with focus events |
| Objects list | Rows are `list item`, selectable; activating one selected it. Their parent is not a list |
| Announcements | "Rectangle: click a corner" and "Line 7 selected" arrived |
| Crates added to `Cargo.lock` | 44 versions (atspi, zbus 5, zvariant, the async-io family) |
| `cargo deny check advisories` | Fails on exactly RUSTSEC-2026-0370, -0371 and -0372 |

Licences of the added crates were not checked.

**Upstream.** The newest `accesskit_unix` (0.24.2, 2026-12-06) still needs zbus 5.19. zbus is at 6.8. The
request to move is open with no change yet (AccessKit/accesskit#881).

### Still needs a real screen reader

- What NVDA and JAWS (Chrome, Edge, Firefox), VoiceOver (Safari and macOS) and Orca actually say.
- Whether `role="application"` with `aria-activedescendant` behaves in Firefox and Safari, and what browse
  mode can reach.
- Whether announcements are spoken once, and whether the first one is missed.
- Whether people find the enable button.
- Orca with Wayland and a real desktop.

## Decision

Decided by the owner on 2026-12-23.

- **Web: W1, our own hidden ARIA copy.** It starts switched off, behind a button, and
  `ACCESSIBILITY.md` claims nothing until a screen reader user has tried it. It is written from our own
  design and the ARIA and egui documentation. The throwaway prototype is a starting point, not the code
  to ship.
- **W2 was not tried.** It was never downloaded as a dependency, built or measured, so nothing here says
  whether it works.
- **Linux: L1, keep the shim** until AccessKit moves to zbus 6 (#761). The owner's decision of
  2026-12-16 stands.

## Consequences

- `deny.toml`, `Cargo.lock` and the shim are unchanged. No new dependency.
- The web work is its own ticket under M7, #843, in stages: role mapping (including the Objects list),
  actions, and a first pass with a real screen reader.
- We maintain the mirror ourselves, and must follow egui's AccessKit tree when egui is upgraded.
- Revisit Linux when AccessKit/accesskit#881 closes (#761 lists the steps).
- The virtualised Objects list limits what a screen reader can browse on every platform. Keyboard
  access to every row is #842.
- "Still needs a real screen reader" above stays open: deciding the route has not tested any of it.
