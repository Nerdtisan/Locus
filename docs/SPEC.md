# Locus — Specification

> **Living spec.** This is the contract for the project: code, issues and ADRs cite it by section (e.g. `docs/SPEC.md §11`). Section numbers are stable — add new material inside existing sections or append new ones; never renumber.
> Status: pre-code. Milestone 0 (spikes & scaffolding) is next. Decisions are recorded in §0 and, once spikes complete, in ADRs under [`docs/adr/`](adr/).
> Working agreement for Claude Code: see [`CLAUDE.md`](../CLAUDE.md).

---

## 0. Decisions log

Decisions taken on **2026-11-04** after reviewing the initial brainstorm. Where an item is still being spiked, §12 notes the ADR that will close it.

| Topic | Decision |
|---|---|
| GUI | **Decided** ([ADR 0001](adr/0001-gui-framework.md)): `eframe` 0.35 + `egui_dock` + `wgpu` (as in Parchment); canvas drawn with the egui painter first, the wgpu paint-callback renderer kept as the measured upgrade path. Bevy spiked and not chosen (decided 2026-11-04). |
| Platforms | Windows, macOS, Linux and web. Web = full editor; the MCP server is desktop-only at first. Plugins run on desktop (`wasmtime`) and, from M4, in the browser: the owner moved the browser plugin runtime from "after M4" into M4 on 2026-11-11; it runs the component's core module in a Web Worker with the same limits except fuel ([ADR 0016](adr/0016-web-plugin-runtime.md), 2026-11-12). |
| Solver | Pure Rust only (SolidCraft extract, another Rust GCS, or our own). libslvs/PlaneGCS spikes dropped because they block wasm. Backend chosen 2026-11-04 by [ADR 0002](adr/0002-solver-backend.md) (`ezpz`), then superseded the same day by [ADR 0007](adr/0007-solver-backend-without-paste.md): the owner declined ezpz's `paste` advisory (RUSTSEC-2024-0436), so `locus-solver` owns the whole solver (sparse Levenberg–Marquardt, own sparse LDLᵀ, own Jacobian-rank DOF/redundancy analysis), with no third-party dependencies. |
| Toolchain | Both: Parchment-style Docker dev container (Linux build/test, Windows cross-compile, `wasm32` + `trunk`), plus a native macOS runner in CI. No host Rust toolchain. |
| Rust version | Always the latest stable Rust (1.99 today) and the newest edition (2024). `rust-version`, the dev container and the macOS CI job move together; no separate MSRV (decided 2026-11-04). |
| Naming | App **Locus**: `locus-*` crates, GUI binary `locus`, headless CLI binary `locus-cli` (decided 2026-11-04, PR #78), `.lcs` drawings (`.locus` until #943 and still taken), `.locusplugin` archives, WIT package `locus:plugin@1.0.0`. Replaces the earlier placeholder name. |
| Licence | As §2 / §15.6: AGPL-3.0-or-later core, MIT OR Apache-2.0 `locus-plugin-api`, CLA, plugin exception, `cargo-deny`. MPL-2.0 dependencies allowed (decided 2026-11-04, PR #80). |
| Web hosting | GitHub Pages (https://nerdtisan.github.io/Locus/), deployed only from `main`; PRs and `dev` build the web app without publishing (decided 2026-11-04, #38). Browser open/download plus OPFS/IndexedDB autosave. |
| Packaging | Windows Inno Setup + portable zip, macOS `.dmg`, Linux AppImage, Flatpak and `.deb`. |
| Input | Mouse + keyboard first; touch/pen is an M4 epic. |
| Fonts | `skrifa` + `harfrust` instead of the unmaintained `ttf-parser` / `rustybuzz` (decided 2026-11-04). |
| Entity IDs | Document-scoped monotonic `u64` (`next_id` saved in the file, never reused); plugins and paste/import get IDs remapped by the host. [ADR-0003](adr/0003-entity-ids.md), 2026-11-04. |
| File format | A drawing file is RON (`ron` 0.12), `BTreeMap`-ordered, finite floats only; JSON only as an export view. [ADR-0004](adr/0004-file-format.md), 2026-11-04. |
| MCP SDK | `rmcp` 3.8; target MCP revision 2026-07-28, also accept 2025-11-25 clients. [ADR-0005](adr/0005-mcp-sdk.md), 2026-11-04. |
| MCP network clients | Opt-in **Allow network clients** setting, off by default: also bind one chosen private IPv4 address and accept only allowlisted private clients (empty list by default). Token, `Origin` refusal, scopes and approvals unchanged; plain HTTP, so the UI recommends an SSH tunnel or Tailscale instead (§16.4). A deliberate change to loopback-only, owner decision 2026-11-12, #272. |
| MCP Docker clients | Opt-in **Allow Docker clients** setting, off by default: the HTTP server also accepts `Host: host.docker.internal`, so clients in Docker Desktop (e.g. Open WebUI) can connect. Still bound to 127.0.0.1, token and `Origin` refusal unchanged (§16.4). Owner decision 2026-11-12, #270. |
| Plugin exception | Classpath-style "Locus Plugin Exception" drafted in [ADR-0006](adr/0006-plugin-licence-exception.md), 2026-11-04; not in effect until legal review (#83). |
| Booleans | Exact line/arc booleans owned by `locus-region`, sharing the region-detection arrangement; no flattening or arc refit (decided 2026-11-05, [ADR 0008](adr/0008-booleans-and-arcs.md)). |
| Plugin API | WIT package `locus:plugin@1.0.0` (draft until the M3 host): one world per plugin kind, none importing anything (deny by default), exporters get the same validated export model as built-in writers ([ADR-0009](adr/0009-plugin-api.md), 2026-11-05). Text ships in core, not as a plugin (§9). |
| Recipes | Mirror/patterns/offset are recipes in the document; instances are real driven entities, mirror solved by `Symmetric` constraints, patterns regenerated after the solve; instance IDs stay with the recipe ([ADR-0011](adr/0011-associative-recipes.md), 2026-11-10). |
| Offsets | Exact line/arc offsets (areas and open chains, round or miter joins) owned by `locus-region` as a Minkowski sum/difference through the ADR 0008 booleans; `cavalier_contours` measured and not chosen (decided 2026-11-10, [ADR 0010](adr/0010-offsets.md)). |
| Object style (M5) | **Decided** (#287, #284): each entity stores its own style (stroke colour or "by layer", stroke width, pen number, fill, opacity); `Operation::Draw` has no parameters any more. File format **v13** moves each Draw layer's pen onto that layer's entities; a default style is not written. Edits go through one `SetStyle` command per user action (a whole multi-selection is one undo step). Export: Draw layers write each object's own style; the machine layers (Cut, Score, Engrave, Drag-knife) write the machine profile's colour and hairline, because LightBurn and Cricut read colour as the operation. Owner decisions 2026-11-13, [ADR 0017](adr/0017-fusion-style-ui.md). |
| Raster export (M5) | PNG joins SVG, PDF and DXF as a built-in export format, in the export dialog, the OUTPUT ribbon tab and `locus-cli` (§8 Formats). Rasteriser `tiny-skia` (BSD-3-Clause) with its `png` encoder, pure Rust without SIMD so the core crates still build for wasm32. Owner request 2026-11-14, #332. |
| UI (M5) | Fusion-style sketch UI: ribbon grouped Create / Modify / Constrain / Inspect / Insert / Select, browser, sketch palette, context inspector, right-click marking menu (pan on middle-drag / Space+drag), Fusion's sketch keys, one pick → drag/type → Enter/Esc → editable-dimension tool model; built on an action registry and a tool trait. Style (stroke colour, width, pen number, fill, opacity) belongs to each object, not the layer; placed text stays re-editable. Owner decisions 2026-11-13, #293, [ADR 0017](adr/0017-fusion-style-ui.md). |
| Machine profile per document (M5) | **Decided** (owner, #419, 2026-11-18): the document's machine profile drives more than export. A profile names its machine kind (laser, pen plotter, vinyl cutter or generic), which sets the operation new layers get (Cut, Draw, Drag knife; Draw when generic or no profile) and the operations layer pickers offer. Its bed is drawn on the canvas, Machine preview uses it, and every export defaults to it, `locus-cli export` included. It is chosen from the app bar, File ▸ Machine profile and the Inspector. Changing it is one undoable `SetProfile`, and layers are never rewritten silently: the app offers to update them, as one more undo step. The document still stores only the id (format v11), so no format change. The machine kind lives in the profile JSON and defaults to generic. |
| Job placement on the bed (M5) | **Decided** (owner, #443, 2026-11-18): Machine preview became a dockable pane (it can also float in its own window). It shows the profile's bed at true proportion with the job drawn as the machine makes it. The job can be dragged on the bed, snapping to the edges, centre and corners, or placed by numeric X / Y from the machine origin. The placement is a document offset (format **v18**) set by one undoable `SetPlacement`. Once placed, export moves the design by that offset and writes the whole bed as the page. Until then, export frames the design itself, as before. The export dialog shows the same bed view. |
| Fills belong to regions (M5) | **Decided** (owner, #451, 2026-11-18, supersedes the paint-order part of #422): every closed region (a `locus-region` face) has its own fill colour and opacity. Objects have no fill. Strokes always draw above every fill, on the canvas and in SVG, PDF and PNG, so no fill can hide a line. A region's fill is set by selecting the region (#370) and using the Inspector's Fill section. Format **v19**: object fills migrate to the regions whose outer boundary they formed, the regions the canvas showed filled since #338. Holes stay open. Fills stay visual: only Draw layers export them, and machine output and Engrave hatch are unchanged. |
| Cover layers below (M7) | **Decided** (owner, #875): a Draw layer may tick **Cover layers below** (format **v56**, left out of the file while off). Its fills are then painted over everything on the layers beneath it, lines included, so the #451 rule "strokes always draw above every fill" holds except there. A picture only: covered lines stay in the drawing, a plotter still draws them, and machine layers' lines are never covered. The Export window's **Leave out covered lines** (#877, unticked at start) trims the hidden parts of Draw lines from what is written. |
| Halftone fills (M7) | **Decided** (owner, #1043, 2026-12-30): a region fill can be a **halftone**, dots that change in size, as well as a colour or a gradient. The dots are real shapes. The first build shows and exports them (SVG, PDF, PNG from Draw layers). The second cuts the dots out as **holes** on Cut and Drag knife layers, behind a tick box that is off to start, keeping a solid edge and 0.5 mm of material between holes; the third has a pen plotter draw them and an Engrave layer engrave them, only the dots, in place of the shape's whole area (owner, 2026-12-31) (§6.3, §8, §10). |
| Crossing warnings (M7) | **Decided** (owner, #900): "segments intersect" warns only on layers that cut or score, once per layer with the number of crossings (§8). Only the warning changes, never the drawing or the exported file. |
| Engrave modes (M5) | **Decided** (owner, #455, 2026-11-18): Engrave layers get a mode, as in LightBurn: Fill, Line, Line + Fill or Offset fill. They also get an overlap rule, Even-odd or Union. Format **v20**. Older Engrave layers migrate to Line + Fill, not Fill, because they kept their outline and their export must not change; the ticket's "existing layers become Fill" is flagged in the PR. Machine preview draws the engrave hatch or rings faint, so the spacing reads and the region's fill shows through, and the legend explains it. The mode is per layer. A per-object override doesn't fit the model, since operations belong to layers (§4); put shapes on another Engrave layer instead. |
| Regions per layer (M5) | **Decided** (owner, #457, 2026-11-19): regions are built per layer, so another layer's shape never cuts, fills or hides a layer's region. One resolver gives the canvas, the Inspector and export the same fill. When an edit on the same layer splits a filled region, every piece inside the old region keeps the fill. Format **v21** moves old cross-layer region keys (fills and booleans) to the per-layer region in the same place. |
| Styles (M6, proposed) | **Proposed** ([ADR 0019](adr/0019-line-brush-fill-styles.md), #425, 2026-11-24; owner sign-off of [`docs/ux/m6-mockup.html`](ux/m6-mockup.html) pending): each object keeps its own line style (caps, joins, dashes, width profile, multi-strokes, a brush reference); brush definitions are copied into the document and kept in a user library; gradients go on region fills only. A new core crate `locus-stroke` expands styles into real geometry (exact on ADR 0010 offsets where it can; variable width measured by spike first), bounded as §6.2.1 and wasm32-clean. Machine layers cut the centreline unless the layer is set to **Styled**; pen plotters get dashes as pen-downs and wide strokes as outline + hatch. One format bump per ticket that stores data. Gradients are a per-fill option **Rotate with shape** (default on). Auto trace is Locus's own implementation of the published Potrace algorithm. Spikes S1–S3 (2026-11-24): variable-width outlines keep cubic Béziers, with biarcs only for the cleanup boolean and arc-based output (owner-approved 2026-11-24); **Expand to geometry** has a tolerance setting, default 0.01 mm (owner-approved 2026-11-24), while export always uses `EXPORT_TOL`; calligraphic sides use the nib's support point, not ADR 0019's normal-offset formula; the canvas draws cached sampled meshes and the exact engine runs for export, Expand and Machine preview. |
| Owner decision 2026-11-24 (M6 design, #425) | **Decided** (owner, on ADR 0019's open questions): (1) §1's non-goals are reworded: gradients are visual region fills with a defined machine result, and the timeline is undo history plus recipes, not a feature tree. (2) Each gradient fill has a **Rotate with shape** option; when on, its frame follows the region's move, rotation and scale instead of the axis-aligned box. (3) Auto trace is written in Locus from the published Potrace algorithm (Selinger 2003): no Potrace code and no licence exception. (4) Arcs vs Béziers for variable-width, calligraphic and paint outlines is a measured question in spike S1, decision pending. |
| Owner decision 2026-11-25 (M6 Styled layers) | **Decided** (owner, option A refined, #502/#504): on a **Styled** machine layer only objects with a line style (dashes, multi-strokes, later width profiles and brushes) follow their strokes; plain objects follow their centreline, and width alone doesn't count. Machine preview marks the paths that follow styled strokes. A per-object override (option C) is filed for later, not built. [ADR 0019](adr/0019-line-brush-fill-styles.md) decision 4. |
| Boolean results (M6) | **Decided** (owner, #602, 2026-12-01 and 2026-12-02): a boolean's result is a real region-like shape with its own fill and style, on its first target's layer; its sources are dimmed, stay editable, and are not painted or exported unless **Keep sources**. A source curve that also bounds another region is drawn whole (replaced 2026-12-23, below). Béziers in results export as arcs within tolerance. Older files keep today's overlay and output until the user turns the result on. Format **v43**; §6.3. |
| Boolean sources cut to what is left (M7) | **Decided** (owner, 2026-12-23, #866): replaces the "drawn whole" rule of **Boolean results (M6)**. Parts of a boolean's source curves inside its shapes are no longer drawn or cut, whatever is drawn across, around or against them; the result's outline is drawn whole. A side shared with another shape is drawn by the outline, in the joined shape's style; it stays on the other shape's line where the outline is hidden or on another layer. §6.3. |
| Holes inside a joined shape (M7) | **Decided** (owner, 2026-12-23, #868, #870): a closed shape drawn inside a joined shape keeps its own fill, and a per-boolean **Fill over holes** setting covers the unfilled ones; new joined shapes start with it unticked (the hole starts empty). **Pieces** (owner, 2026-12-24, replacing that day's earlier rules for a shape crossing the outline): a piece is what you can see closed off by lines that are drawn. Each has its own colour and a click colours it alone; lines a boolean hides don't divide pieces; a moved shape keeps its colours. Format **v55**; built in #870. §6.3. |
| Boolean picks take whole shapes (M6) | **Decided** (#706, 2026-12-15; the owner for Subtract, the lead for Union and Intersect): a click takes the whole outline that was drawn, not one area between lines, with **Single areas** as the other choice. Stored booleans, the command API and the file format are unchanged. §6.3. |
| Convert to shapes (M6) | **Decided** (owner, #602, 2026-12-08, option A): Convert makes a boolean's result plain curves with its fill and removes the boolean, deleting the source curves that only outlined its sources and clearing their fills, so the picture and the cut are unchanged; curves that also outline something else stay and aren't repeated; Keep sources keeps the sources; a kept text letter's hole is refused ("Turn on Cut out for the text, or convert the text to curves first"). §6.3. |
| Booleans follow their shapes (M7) | **Decided** (owner, #708, 2026-12-16): a per-boolean **Follow shapes** switch keeps a boolean working when its shapes are pulled apart. On for new booleans of whole shapes, off for single-areas ones and every older file. Format **v48**; §6.3. |
| Portable user library (M6) | **Decided** (owner, #571, 2026-12-02, on [ADR 0020](adr/0020-portable-user-library.md)'s questions, as recommended): everything the user makes outside a document (gradient presets, brushes, machine profiles, toolbar pins; later dash and width presets, shortcuts, swatches) lives in one JSON `.locuslib` file in Locus's own data folder, which can be moved to a chosen folder. When two computers changed the same item, both are kept. Units, theme and display toggles stay out. Toolbar pins are in Export everything by default. Secrets (the MCP token, plugin grants), recent files and window layout are never in it. §10. |
| Scatter colour jitter (M6) | **Decided** (owner and lead, #622, 2026-12-08): a scatter brush's copies can each take a colour of their own: **Random** (Hue ±, Saturation ±, Lightness ±, Any colour; artwork of several colours shifts together or takes one colour per copy) or **From a list** (colours with weights, in order or at random; one colour per copy). Colours come from the use's seed on a stream of their own, so turning jitter on never moves a copy. Stroke-coloured artwork jitters from the object's stroke colour. A per-brush **Max colours** (default 64, 1–1024) bounds the distinct colours on a path; past it a copy takes the nearest colour already used. Format **v44**; §10. |
| Export anyway (M7) | **Decided** (owner, 2026-12-22, #809): blocking validation errors can be overridden with one tickbox, the same for every export format; no check becomes a warning (§8). |
| Screen readers (M7) | **Decided** (owner, 2026-12-23, #642): the web build gets Locus's own hidden ARIA copy of the interface, off until turned on, with no new dependency; `egui-web-accesskit` was not tried. Linux keeps the adapter shim until AccessKit moves to zbus 6 (#761), leaving the decision of 2026-12-16 in place. §12.19, [ADR 0024](adr/0024-screen-readers-web-and-linux.md). |
| Extension snaps (M7) | **Decided** (owner, 2026-12-23, #859, after trying a test build): a line's extension lines a point up and never ties it, in every sketch and tool, with no setting (§6.2). |
| Milestones M5 and M6 | M5 "Fusion-style UX" was added from owner feedback after M3 and accepted on 2026-11-23 (#295). M6 "Line, brush and fill styles" was planned by the owner on 2026-11-18 (epic #424) and starts with a design pass and ADR (#425). Both are listed in §13. |

---

## 1. Purpose

A cross-platform Rust app (desktop and web) for creating precise 2D vector designs using **Fusion 360–style constrained sketching**, outputting **SVG, PDF and DXF** for:

- Pen plotters
- Vinyl cutters / Cricut-class machines
- Laser cutters / engravers

It replaces the Inkscape/Affinity workflow where precision is achieved by eye and snapping, with a geometric constraint solver.

### Goals
- Exact geometry via geometric + dimensional constraints, solved live.
- Machine-oriented output: layers map to **operations** (cut / score / engrave / draw), not visual styles.
- Clean, validated exports that machines and their host software (LightBurn, Cricut Design Space, plotter tools) accept first time.
- Native desktop on Linux, Windows, macOS.
- **Web**: the full editor runs in the browser (`wasm32-unknown-unknown`, hosted on GitHub Pages) with browser open/download and OPFS/IndexedDB autosave. Plugins and the MCP server are desktop-only at first (§3).
- Mouse + keyboard first; touch/pen input follows in M4 (§13).

### Non-goals (explicit)
- General illustration / Illustrator replacement (no raster effects, raster editing or artboards for print design). Gradients are allowed only as visual region fills with a defined machine result (M6, #436; owner decision 2026-11-24).
- A parametric feature tree. **One constrained sketch per document.** The M6 timeline (#446) is the session's undo history plus a list of the document's recipes, not a feature tree (owner decision 2026-11-24).
- 3D of any kind.
- Re-importing exported SVG/DXF as editable native documents (import as reference geometry only, later milestone).
- Direct machine control / G-code streaming (possible far-future plugin, out of scope).

---

## 2. Licence & governance

- **AGPL-3.0-or-later.**
- **CLA required from the first external contribution** (preserves option for dual-licensing or a hosted/WASM offering later). Set up CLA bot before accepting PRs.
- Dependency licence policy: MIT / Apache-2.0 / BSD / Zlib / MPL-2.0 / LGPL / GPLv3+ allowed, plus permissive equivalents (ISC, BSL-1.0, Unicode-3.0, CC0-1.0, MIT-0, 0BSD); the exact list is `deny.toml`. Anything GPLv2-only or proprietary is **forbidden**. Enforce with `cargo-deny` in CI from day one.

---

## 3. Architecture

Cargo workspace. Core is UI-agnostic and headless-testable; must also compile to `wasm32-unknown-unknown` (no filesystem/threads assumptions in core crates). The web build ships the same core crates plus the GUI shell; it is a first-class target, not a demo.

**Desktop-only at first:** `locus-plugin-host` (`wasmtime` does not run inside a browser) and `locus-mcp` (needs a local process / loopback socket). The web build compiles without them; a browser plugin runtime is a later epic (§13).

```
crates/
  locus-geom/        # Entities, math, tolerances, arc/line/spline primitives (f64, mm)
  locus-solver/      # Solver trait + backend(s); DOF analysis; conflict reporting
  locus-doc/         # Document model, layers, IDs, undo/redo command stack, file format (de)serialisation
  locus-region/      # Closed-profile/region detection, non-destructive booleans, offsets
  locus-export/      # Validation pipeline + SVG / PDF / DXF writers, kerf/tool offset application
  locus-text/        # Single-line (Hershey/EMS) + outline font → geometry
  locus-trace/       # Auto trace of raster references (M6, #461): Locus's own Potrace-method tracer, centrelines, colours
  locus-plugin-api/  # WIT interface definitions + Rust guest SDK for plugin authors (see §15)
  locus-plugin-host/ # wasmtime-based plugin runtime, capability enforcement, plugin registry
  locus-mcp/         # MCP server exposing document/sketch operations to external AI clients (see §16)
  locus-app/         # GUI shell for desktop + web (framework chosen by ADR — see §12)
  locus-web-a11y/    # Web build only (#843, ADR 0024): hidden ARIA copy of the interface for screen readers. Its own crate so a browser test can run it; core crates never depend on it
  locus-cli/         # Headless: validate/export a .locus file (used in tests + CI); builds the `locus-cli` binary
```

### Key crate candidates (verify licences + maintenance before adopting)
| Need | Candidate |
|---|---|
| Curve math | `kurbo` |
| Offsets with true arcs (kerf, inset) | ~~`cavalier_contours`~~ — Locus-owned in `locus-region` ([ADR 0010](adr/0010-offsets.md)) |
| Booleans | ~~`i_overlay` or `geo`~~ — Locus-owned exact arrangement in `locus-region` ([ADR 0008](adr/0008-booleans-and-arcs.md)) |
| Tessellation for rendering | `lyon` |
| DXF write | `dxf` crate |
| PDF write | `krilla` or `printpdf` |
| Font parsing & shaping | `skrifa` (parsing, Google Fonts `fontations`) / `harfrust` (shaping, HarfBuzz port). Replaces `ttf-parser` / `rustybuzz`, which are unmaintained (RUSTSEC-2026-0192). |
| Serialisation | `serde` + `ron` (or JSON) |

### Solver backend
- Define a `Solver` trait in `locus-solver`; backends are swappable.
- **Pure Rust only (decided 2026-11-04).** The solver must build for `wasm32-unknown-unknown` with the rest of the core, so C/C++ backends are out. The earlier libslvs (SolveSpace, GPLv3+) and PlaneGCS (FreeCAD, LGPL-2.1+) FFI spikes are **dropped**; both remain behaviour references (§18).
- Spike in Milestone 0, pick one by ADR:
  - **SolidCraft's sketch solver** (pure Rust, MIT OR Apache-2.0 — see §18). **Spike this first.** Determine whether its 2D sketch/constraint code is separable (or can be extracted as a crate). Assess: crate boundaries, coupling to its 3D kernel, robustness on the §5 constraint set, drag performance, test coverage. Project is young and largely AI-assisted, so verify quality with our own test suite rather than trusting it. Retain upstream copyright/licence notices on any reused code.
  - Any other mature pure-Rust 2D GCS; adopt only if it handles the constraint set in §5 with acceptable robustness.
  - **Our own** solver in `locus-solver` (e.g. Newton / Levenberg–Marquardt over constraint residuals with graph decomposition), if neither of the above is good enough.
- Solver requirements: incremental re-solve during drag (target < 16 ms for 500 entities), DOF count, identification of over-constrained / redundant / conflicting constraints.
- **Chosen ([ADR 0007](adr/0007-solver-backend-without-paste.md), superseding [ADR 0002](adr/0002-solver-backend.md)'s `ezpz`):** our own solver in `locus-solver`: sparse Levenberg–Marquardt over Locus's residuals (exact gradients by dual numbers), its own sparse LDLᵀ with a minimum-degree ordering, and its own Jacobian-rank DOF and redundancy analysis. No third-party dependencies. Measured with the harness (now `locus-solver`'s test suite and `cargo bench -p locus-solver`), natively and in `wasm32`: 500-curve worst drag frame 1.4 ms native, 1.7 ms wasm.

---

## 4. Document model

### Units & precision
- Internal unit: **millimetres**, `f64`.
- Display units selectable (mm default; cm, m; inch display allowed but stored as mm).
- Global tolerance constant for coincidence/closure checks (default 1e-6 mm for solver, 0.001 mm for export validation).

### Entities (all have stable `EntityId` — document-scoped monotonic u64, never reused; [ADR-0003](adr/0003-entity-ids.md))
**v1**
- Point
- Line segment
- Circle
- Arc (centre/start/end)
- Cubic Bézier segment (freeform; limited constraints — endpoint coincidence, endpoint tangency, fix)

**v2**
- Ellipse / elliptical arc (a native entity; until then the Ellipse tool draws four constrained Béziers, #648, [ADR 0023](adr/0023-ellipses-as-constrained-beziers.md))
- B-spline / fit-point spline
- Text (as a container entity that generates geometry)

Each entity carries:
- `layer: LayerId`
- `construction: bool` — never exported, rendered dashed. Independent of layer.
- `style` (M5, #287): stroke colour, stroke width, pen number and opacity. Per object, not per layer ([ADR 0017](adr/0017-fusion-style-ui.md)). **Line style (M6, #428, format v25):** end **cap** (butt, round, square), corner **join** (miter with a miter limit 1–100, round, bevel) and **align** (centre, inside, outside; open paths always centre), default round / round / centre and omitted at that default ([ADR 0019](adr/0019-line-brush-fill-styles.md) decision 1). Curves that meet end to end join; elsewhere the stroke caps. **Dashes (M6, #427, format v27):** up to 8 dash/gap pairs in mm, a phase, and **Align to corners** (the pattern is scaled per corner-to-corner span, turns over 15°, with a dash centred on every corner and path end); each dash is capped and joined like a stroke, and a dashed stroke is always centred. **Expand to centrelines** turns each dash into a curve of its own. **Multi-strokes (M6, #429, format v29):** up to 15 extra strokes per object, drawn in list order after its own; each is the exact offset of the path (+ left of travel, outside on a clockwise shape) with its own width, colour, pen, dash and cap. **Width profiles (M6, #426, format v30):** 2–64 width points along the path, each a position (0–1 of the length) and a left and right side as factors (0–20) of half the width, eased smoothly between points; presets Uniform, Taper both ends, Taper start, Taper end, Bulge, Pinch and Pressure (seeded). Curves joined end to end share one profile by length, and a dashed stroke reads each dash's part of it. A profiled stroke is always centred. The **Width tool** (Shift+W) edits the points on the canvas. **Brushes (M6, #430, format v32):** the document keeps up to 256 brush definitions, and an object refers to one, with a scale and a seed. A **calligraphic** brush is an elliptical nib (angle on the page, roundness 0 flat to 1 round, size 0.01–100 mm, **Variation** Fixed, Random (a size per object from its seed) or **Pen pressure** (#688: the size follows the stored pressure of a painted stroke, ×(1 ± amount); a line with none stays fixed)): the stroke is the area the nib sweeps along the path, with the nib at every corner and end. While a brush is set it replaces the width, cap, join, dashes and profile. Commands `AddBrush` (adds and applies, one step), `EditBrush` (every use) and `RemoveBrush` (refused while used, unless the users go back to their plain stroke in the same step). The **Brushes pane** (B, #435) lists the document's brushes and the user's library (user settings, at most 256, plus bundled read-only starters): clicking one draws the selection with it, a library brush being copied into the document first. `.locusbrush` files (JSON, untrusted: at most 1 MB and 256 brushes, every number checked) import into the library and export from it. **Expand to geometry** (`ExpandStyle`, Ctrl+Shift+E) replaces the selected strokes with the plain curves of their exact outlines (lines and arcs; Béziers within the Expand tolerance setting, default 0.01 mm; a width profile's sides stay Béziers fitted within that tolerance), one undo step; recipe instances are exploded first. **Hidden outline (M6, #698, format v46):** `stroke_off`, omitted while false, hides an object's outline and keeps its colour, width and line style for when it is shown again. Its curves still bound their regions, so the fill shows and exports, and still take constraints and snap; Construction can't do this, as it makes no regions. The stroke isn't drawn, exported (SVG, PDF, PNG, DXF, plugins) or sent to the machine as a pass of its own on any layer, and Expand to geometry skips it. An Engrave layer whose mode fills (Fill, Line + Fill, Offset fill) still engraves the inside, with or without a fill colour (owner 2026-12-14). A boolean's result hides its outline the same way. The canvas draws its sketch line as a faint guide, shown always when hovered or selected; **Show hidden outlines** (View, on by default, kept between runs) hides the guide otherwise. While a joined shape's (boolean result's) outline is hidden, the source lines it replaced follow **Show hidden outlines** too: dimmed when it is ticked, not drawn when it isn't (#878); a line that also serves a joined shape whose outline shows, or a part drawn in its own right, stays. With **Keep sources** off, line settings picked on a line that forms a joined outline are that outline's. The Inspector's **Show outline** reaches the whole connected path, with **This curve** as for caps (#619). Export says so for each layer and never blocks: a **note** while something of the shape still goes out (its fill, its hatch or the drawn rest of its path), a **warning** when nothing does, as on a Cut or Score layer or an Engrave layer set to Line, which take no fills, or a plain fill in a lines-only format or on a pen plotter. **Merged overlaps (M6, #619, format v47):** a path whose cap, join, dashes, width or profile changes along it is several strokes, which overlap where they meet. Below 100 % opacity the strokes of one connected path on a Draw layer, of one colour and opacity, are painted opaque and faded together, so the overlap is no darker than the rest. This is the default. The document setting `keep_overlaps` (`SetKeepOverlaps`, one undo step) keeps the darker overlaps. The Inspector's **Merge overlaps** box sets it, for the whole document; while it is off and **Stroke width** is on, the canvas marks each such joint with a small diamond, which is never exported. Either way, **Use one style for this path** gives the whole path the selected curve's width, pen and line style (a **This curve** profile then runs along the path) and leaves colour, opacity and **Show outline** alone. One rule in `locus-doc` (`merged_strokes`) groups the strokes, and the canvas, the blend preview, SVG (a `<g opacity>`), PDF (a transparency group) and PNG all paint its groups. Not merged: a path in one style or at 100 %, drawn exactly as before; curves where three or more meet, as no path runs through them; and strokes painting colours of their own (coloured or jittered brushes, extra strokes in another colour). Machine layers, pen plotters, DXF and plugins have no opacity and don't change. Limit: the canvas re-meshes a whole group when one of its strokes changes. 100 connected Béziers take about 4 ms and 500 about 17 ms, for the mesh alone, without solving or drawing; so about 500 see-through, mixed-style curves in one path go past the 16 ms drag budget (§3). **Objects have no fill since format v19 (#451):** fills belong to regions (§6.3). The style keeps a `fill` field only for older files, which migrate it to regions; commands and files refuse a non-empty object fill.

### Layers
- Layers are **properties on geometry**, not separate sketches. One shared solver space for the whole document.
- Layer fields: `id`, `name`, `colour` (display), `operation`, `export_order`, `visible`, `locked`, `export_enabled`, `cover_below` (Draw layers, §6.3), operation params (see §7).
- **Layer order (M6, #462):** `export_order` is the one layer order. The Browser lists layers in it, the canvas draws them in it (earlier layers underneath, as in the exported SVG) and the exporters write them in it. Dragging a Browser row, Move up / Move down and Alt+↑ / Alt+↓ change it with one `ReorderLayer` command, which renumbers every layer as one undo step (ADR 0019 decision 9).

### Layer rules (decided)
1. **Constraints reference `EntityId`s only, never layers.** Moving an entity between layers preserves all constraints.
2. **Hide** has no solver effect.
3. **Lock** → that layer's geometry is treated as **fixed** by the solver. Before locking, check for constraints from unlocked layers that would become over-constrained/conflicting; warn and list them. **Picking (#950):** anything unlocked under the pointer wins over anything locked. A locked object can still be picked on purpose (a click where nothing else is, its Objects row, Select layer, stepping with `]`), but takes no drag (the drag draws a selection box), and what gathers by sweeping leaves it out: the selection box, Select all, Select chain from an unlocked curve, Select all regions.
4. **Delete layer** → warn, listing every constraint that will be dropped (with the entities on other layers they touch). Deletion is **one atomic undoable command** restoring layer, geometry and all dropped constraints together.
5. Never silently drop or modify constraints.

---

## 5. Constraints

### Geometric (v1)
Coincident, point-on-curve, horizontal, vertical, parallel, perpendicular, tangent, collinear, concentric, equal (length/radius), symmetric (about line), midpoint, fix. Format v49 (#648) adds **scaled offset**: a point held at a fixed share of the vector between two others (`point − from = factor · (b − a)`), which holds an ellipse's handles to its axes; it has no canvas symbol ([ADR 0023](adr/0023-ellipses-as-constrained-beziers.md)).

### Dimensional (v1)
Distance (point–point, point–line, line–line parallel), horizontal distance, vertical distance, angle, radius, diameter, arc length (v2).

### Expressions / parameters
- Named document parameters (e.g. `material = 3`, `kerf = 0.15`) usable in dimensional constraints: `material * 2 + 0.2`.
- Simple expression evaluator (arithmetic, parentheses, `min/max/sqrt/sin/cos/tan`, degree default for angles). No scripting language in v1.

### Stroke-edge constraint reference (v2, differentiator)
- Dimensional constraints may optionally reference a **stroke edge** (offset by pen width / kerf) rather than the zero-width centreline. Primarily relevant to plotter pen width and laser kerf compensation previews.
- **Decided ([ADR 0014](adr/0014-stroke-edge-dimensions.md), #239):** a dimension carries `edge` = centreline / inside / outside; its value is measured to that edge and the solver is given the centreline value (±half the pen width or kerf of each stroked operand). Distances with a line, radii and diameters support it; point-to-point, horizontal / vertical distances and angles do not. Changing the pen width or kerf re-solves; a change that would make a centreline value negative is refused whole. `.locus` format v12.

### Solver UX
- Sketch status: under-constrained (show remaining DOF count), fully constrained (geometry turns distinct colour, as in Fusion), over-constrained (highlight conflicting set, refuse to apply new conflicting constraint, offer to make it a driven/reference dimension).
- Driven (reference) dimensions supported.

---

## 6. Tools

### 6.1 Sketch tools (v1)
Line / polyline, rectangle (2-point, centre, 3-point rotated), circle (centre, 2-point, 3-point), arc (3-point, centre, tangent), polygon (inscribed/circumscribed, n sides), star, ellipse, ovoid, slot, Bézier pen tool, point.

**Star** (M7, #624): centre, then the tip of a point; 3 to 100 points. The points and the corners between them lie on two construction circles about one centre and all edges are equal, so a star can move, turn and change either radius, and a radius dimension on each circle drives it. The point count is fixed once drawn, like a polygon's sides. Points and inner corners can be rounded as they are drawn: they are ordinary fillets, one radius dimension per kind with the others equal to it. The Star dialog has presets (5-point, 6-point, burst, badge).

**Ellipse and ovoid** (M7, #648): each is placed three ways: centre, an end, then the width; two opposite corners of a level box, long axis along the longer side; or both ends, then the width. An ellipse is four constrained Béziers ([ADR 0023](adr/0023-ellipses-as-constrained-beziers.md)) with five degrees of freedom. An ovoid (egg) is four tangent arcs with six: position, angle, length, width and the small end. The Ovoid dialog sets the small end's size as a share of the big end's (20 to 95 %) and can flip which end is small. A typed length or width becomes a distance dimension.

**Paint brush (M6, #434, Shift+B; m6-design §5):** a freehand drag with the mouse, pen or touch becomes one chain of joined Bézier curves (fitted within a tolerance that grows with **Smoothing**, 0–100, default 50) with a width profile (§4): from a pen's pressure, or with a mouse from its speed, subtly (0.6–1.2 × the width; **Speed affects width**, on by default, turns it off). With **Contour** on, the stroke's closed outline is added instead (as **Expand to geometry**). One undo step; no format change. The tool's options (shown in the Inspector's Style section while Paint is active, or in the options bar when the Inspector is hidden) belong to the tool, not the document. Bounded: at most 20 000 samples a stroke (more are thinned evenly, never refused) and 2 000 curves (the tolerance widens until it fits). A pen's pressure is also kept, raw, along the stroke (`LineStyle.pressure`, format v53, #688), whatever brush is on, for a calligraphic nib's **Pen pressure** variation (§4).

**Closing near the start (M6, #662):** a line or pen chain closes when a click lands on its first point. With **Preferences ▸ Drawing ▸ Close shapes near the start** on (off by default; an app setting, not stored in the document), a click within the **Close distance** (screen points, 6–40, default 12, never less than the snap radius) closes it on that point, even where the grid or a curve is nearer, and the point's snap marker shows first.

### 6.2 Modify tools (v1)
Trim, extend, break/split, fillet (adds tangent arc + constraints), chamfer, offset (live/constrained offset entity), mirror (adds symmetric constraints), linear pattern, circular pattern, move/rotate/scale (respecting constraints), toggle construction.

Offsets (the offset tool, kerf and blade offsets) share one engine that keeps true arcs: `locus-region` offsets areas and open chains as an exact Minkowski sum/difference through the ADR 0008 arrangement, with round or miter joins (decided 2026-11-10, [ADR 0010](adr/0010-offsets.md)). The live offset is an ADR 0011 recipe over a chain of curves (distance signed: + grows a closed chain / goes left of an open one; a number or an expression); its curves are regenerated after every solve in the same undo step, stay out of the solver and can't take constraints until exploded (v1 limitation, like pattern instances). An offset may instead be made from a joined shape (#939, format **v57**, `of`): it offsets every outline of the shape's result, holes included, follows the shape in the same undo step (a drag remakes it on release), takes the shape's style and fill while it follows style, goes with the joined shape when that is removed or has no result, stays as ordinary lines on **Convert to shapes**, and keeps its last curves and says why when the shape has none. A joined shape can't be made from its own offset, directly or through others. With the Offset tool, a click on a visible part of a joined shape's outline takes the whole shape, ahead of a source line drawn along it; Chain selection is then ticked and greyed, and a line the joined shape hides is not picked.

Text on a path (M5, #392, owner's flow): the Text on path tool binds an **existing** text to a chain of curves (a line, arc, circle, shape outline or Bézier): click the text, then the path, as one command. The binding is part of the text (`TextData::path`, format v17: the curves, offset, side, flip and a per-glyph cache laid out with the font), so it stays one text entity, re-editable in the text dialog (#222), and its geometry is its glyphs bent along the path whenever it is drawn or exported, so it follows the path when the path changes, without the font. Dragging bound text slides it along the path (one undo step on release). The path runs left to right when open and clockwise when closed (a circle from its bottom, so centred text sits on its top); the text's own alignment places it, and the offset slides it from there. The Inspector sets side (above or below), flip and offset, and Detach puts it back as straight text at its anchor. A path that is deleted leaves the text straight.

Auto-constraint inference while drawing (horizontal/vertical/coincident/tangent snap hints), toggleable — mirrors Fusion behaviour.

Dragging a point or a curve's end snaps as a drawing click does (#647): onto points, then lines and curves, then the grid, with the same markers. Releasing on a snap joins the point in the same undo step as the drag: coincident with a point, on a curve, or at a line's midpoint. View has three snap options: Snap to grid, Snap to geometry (points), and Snap to curves (lines and curves, with geometry on). Holding Alt during a drag turns snapping and joining off for it.

**A line's extension lines up only (#859):** a click or a drag near where a line would carry on beyond its ends snaps onto that direction, with a dashed guide from the end, and adds no constraint, whatever the tool. The guide reaches any distance, so a tie there could land on a line far away and move it in a later drag (traced pictures are full of short lines). Snaps straight onto a point, a curve or a midpoint still tie. **Coincident** adds the tie by hand, and ties already saved in a drawing stay.

### 6.2.1 Mirror & pattern (detail)

All are **associative**: stored as a recipe (source entity IDs + parameters), regenerated on solve, so editing the source updates every copy. Each has an **Explode** command to convert copies into ordinary independent geometry.

**Mirror**
- Mirror line: any line or construction line (can itself be constrained/dimensioned).
- Implemented by adding **symmetric constraints** between source and mirrored points (Fusion behaviour), not by copying coordinates — the mirror solves with the sketch.
- Option: merge mirrored geometry that lands on the mirror line (avoid duplicate segments → double cuts).

**Linear (rectangular) pattern**
- Direction 1 + optional direction 2 (each defined by a line/edge or X/Y axis).
- Per direction: count, and either spacing or total extent; symmetric option (pattern both ways from source).
- Count and spacing accept **expressions / document parameters** (e.g. `count = floor(width / pitch)`).
- Per-instance **suppress** (click to skip an instance, e.g. remove holes that hit a fold line).

**Circular pattern**
- Centre: any point (constrainable). Count + total angle (default 360°) or angular spacing; symmetric option.
- Option: rotate instances with the pattern or keep orientation fixed.
- Per-instance suppress; expression-driven parameters.
- **Include region fill / Include style (M6, #536, format v33):** per pattern, set in the Pattern dialog and later in the timeline, one `SetRecipeInclude` command. With fill on, the copies' regions take the source region's fill, opacity and gradient and follow it (resolved, not stored; a copy's own fill wins; a **Rotate with shape** gradient turns with rotated copies; Explode keeps the fills). With style on (the default, as before) copies take the source's style and follow it; off, they have the default style. **Mirror and Offset have the same options (#563, format v36):** a mirror's Rotate with shape gradient flips with the copy; on an offset of one closed chain, the region the offset's own curves bound (the band round the source when outward, the area inside when inward) takes the source region's fill, and its style follows the source. New patterns and mirrors start with both on, new offsets with the style only; an older file's offsets keep the style they took when made.

**Pattern along path (M7, #629, format v50)**
- Instances spaced along a curve/profile by count or pitch, with orientation tangent-to-path or fixed. Useful for perforations, stitching holes, decorative borders.
- Path: a line, arc, circle, Bézier or a connected chain of them, open or closed; not one of the sources or their copies. Distance is measured along the path as text on a path measures it.
- **Count** spreads that many from start to end (all round a closed path with no End); **Spacing** places one every N mm. **Start** and **End** are mm in from the ends (on a closed path Start moves the first copy round), **Offset** is mm to the left of travel, **Flip direction** travels the other way. All accept expressions. New patterns run left to right however the path was drawn.
- The sources stay where they are. A copy has the centre of the sources' bounding box on the path and, is turned as **Rotation** says: **Lie along path** (the default; the sources' x axis follows the path's direction at the copy's own point, and Flip direction doesn't turn copies over), **Turn from start** (by how far the path has turned since its start) or **Upright** (not at all); a slot that lands on the sources gets no copy. Suppress, Include and the instance limit as for the other patterns.
- **% of size** (format v59, #755): like Spacing, with the distance from centre to centre a percentage of the sources' size along the path, so the gaps follow a resize. The size is that of the box round the drawn curves (not stroke width or control points): its width along the sources' x axis with Lie along path, otherwise its extent the way the path runs at the first copy. At 100 the boxes touch on a straight run. It is not a length, so it is never converted between mm and inches. 0 or less is refused, as are sources with no size that way; if an edit leaves a pattern so, its last copies are kept and the reason shown. Switching between Count, Spacing and % keeps the copies as near as can be to where they were.
- **Start and End flags** (#755): on the canvas while the dialog previews, and on a finished pattern whose copies are selected with Select; Start filled, left of travel, End hollow, right. Dragging one previews the copies and writes Start or End as a plain number (step 0.1 mm or 0.01 in; ten times that with Shift), in one undo step on a finished pattern; Esc puts it back. On an open path neither passes the other; on a closed one Start moves the first copy (within one lap) and End dragged onto Start means all round. With Count the same copies spread over the new length; with Spacing or % their number changes, and the drag stops before a copy with something attached would go. No flags while the objects are on a hidden or locked layer or another tool is active. The Start and End boxes are the keyboard way.
- Later: random order, size and rotation, and an attachment point (#755).

**Constraint behaviour**
- Source geometry is fully editable and constrainable. Instances are **driven**: they can be referenced by other constraints (e.g. dimension to an instance) but not directly dragged.
- Pattern parameters appear as editable dimensions on canvas, like Fusion.
- Instance count limit with warning (default 10 000 instances) to protect solver/render performance.
- **Decided ([ADR 0016](adr/0015-two-phase-solve-for-pattern-instances.md), #194):** constraints onto pattern instances (geometric, driving and driven) are solved in a second phase with the pattern, its sources and what it reads held fixed, so they move only other geometry; one that would need the pattern to move is refused. Offset and plugin-object instances still take no constraints. Mirror instances are solved and accept any satisfiable constraint.

**Export interaction**
- Overlapping instances are flagged by the §8 duplicate/overlap validation.
- Patterns are flattened to plain geometry on export (DXF/SVG have no associative patterns).

### 6.3 Regions & booleans
- Automatic closed-profile detection from sketch geometry (as Fusion does), producing **regions**.
- **Regions are per layer (M5, #457, format v21).** Each layer's regions come only from that layer's curves, because layers are separate machine operations. A shape on another layer never splits, fills or hides a region; overlaps within one layer still make separate regions. Layers' regions may overlap each other: a click selects the active layer's region first, then the innermost. Region keys name entities, which belong to one layer, so keys never collide. Loading a v19 or v20 file moves every fill and boolean key that named a face cut by another layer's shape onto the per-layer region in the same place.
- **Layers can act on one another, if asked (M6, #459, format v35, [ADR 0019](adr/0019-line-brush-fill-styles.md) decision 6).** **All layers interact** (document, off by default) or a layer's **Cut by** list: those layers' curves divide its regions, and the pieces stay its own and keep its fills. **Knock out by:** those layers' closed areas are taken out of its fills, on the canvas, in export, and out of Engrave filling. Links are directional, hidden layers don't cut, and letters (#538) aren't cut. A key bounded by another layer's curve also names its own layer. Each Draw layer also has a **blend mode** and **opacity**, visual only (machine layers ignore them): its fills and its strokes are each one group, as fills stay under every stroke. PNG export and the Raster preview follow the W3C compositing formulas in every mode; Hue, Saturation, Color and Luminosity are computed by Locus, as tiny-skia gets them wrong (#614). **GPU blending (M6, #565, [ADR 0021](adr/0021-gpu-layer-blending.md))** is the other choice in Preferences (Raster preview is the default): the graphics card draws the blended layers every frame. Its off-screen pictures may take at most **512 MB of graphics memory on a discrete GPU and 256 MB on an integrated one** (decided by the owner on 2026-12-09); over that, or on a software renderer, or after the first graphics error or three slow frames (over 33 ms) in a row, the canvas draws with the Raster preview, and says why. Deleting a layer drops the links to it in the same step. The Inspector says in a sentence per link what it does or why it does nothing, marks it on the canvas, and **See the result** hides the linked layers' fills (view only, #597). Commands `SetLayerBlend`, `SetLayerRegions`, `SetLayersInteract`. **Exported fills follow layer order**, as the canvas paints them (before, the order of their keys).
- **One fill resolver (#457).** The canvas, the Inspector and export all ask the same function for a region's fill: the fill stored under its key (a stored "no fill" hides an inherited one), or else the fill of a region that an edit on the same layer split. That region is rebuilt from its own curves on the current geometry, and **every piece inside it keeps the fill**; a new region outside it doesn't take the fill. Export writes the stored colour and opacity. Per-layer files carry only their layer's shapes and fills, all on the same page and origin so they line up in LightBurn and Cricut, and the export dialog says so.
- **Region fills (M5, #451).** Each region has its own fill: a colour, or none while remembering the last colour (#388), plus an opacity from 0 to 100 %. Fills are keyed by the region's stable key, the entities on its outer boundary (ADR 0008). A fill whose region disappears is kept and comes back with the region. Nested or overlapping shapes give separate regions, filled independently. For example, the ring between a rectangle and an inner loop is its own region, apart from the loop's inside.
  - Setting a fill: select regions (click inside a closed shape, #370), then use the Inspector's **Fill** section (on/off, colour, opacity). Each change is one undoable step (`SetRegionFill`).
  - Drawing: the canvas draws fills under all geometry, at their opacity, while Show fills is on.
  - Export: SVG, PDF and PNG write every fill, even-odd so holes stay open, before any stroke. SVG puts them in one `fills` group, with `fill-opacity`; PDF and PNG use alpha.
  - Machine output: fills stay visual. Only regions on Draw layers export a fill, because machine software reads every path as a cut. Engrave hatch is unchanged: it already fills the faces enclosed by the Engrave layer's paths, holes respected.
- **Halftone fills (M7, #1043, format v60).** A region's fill can be a **halftone** (`RegionFill.halftone`, never beside a gradient): dots in the fill's colour and opacity, with empty gaps.
  - **Cut dots out as holes** (format v61, off to start). On a **Cut** or **Drag knife** layer each dot is cut as a hole; with the box off only the outline is cut. Other operations ignore it. A hole keeps at least **Keep at least** mm of material (0.5 to start, 0.1 or more) to the next hole and to the outline: a dot that would not at the outline is **left out**, so the edge stays solid, and dots too big for it are **cut smaller**: the fade is held under the largest size that fits, so its steps stay even and smaller dots shrink a little too (the sizes typed are kept). What the machine burns is allowed for, so the gap drawn is that figure plus the kerf on a Cut layer without compensation, the figure with Outside compensation, and the figure plus twice the kerf with Inside. Kerf and blade offset then apply to each hole. Dots too small to cut are left out: under kerf + 0.1 mm with compensation, 0.3 mm without, and 4 × the blade offset on a Drag knife. **These three limits are estimates until a test cut.** A **Line** pattern is cut as **slots**: each line stops the kept distance short of the outline and of every hole in the shape, and a stretch shorter or narrower than the least hole is left out and counted. Long, thin strips between slots can bend or lift; a larger **Keep at least** makes them stronger. The line under the tick box gives the holes or slots to cut and how many are smaller or left out.
  - **Pen plotter** (a plotter profile, Draw and Engrave layers). The pen is the profile's pen width. A dot no wider than the pen is **one touch**: a line 0.025 mm long, so every program keeps it; the words say it is drawn one pen wide, wider than shown. A wider one is its outline half a pen inside the edge and, on a Draw layer, rings a pen apart inwards with a touch in any gap left, so the ink ends where the dot does. A dot the outline cuts is filled as a wide stroke is (#578); a piece nowhere wider than the pen is one line along it, or a touch if no longer than the pen, never its two edges. A **Line** pattern's strip is outline and hatch where it is wider than the pen and one line along its middle where it isn't, every other row run the other way, and the words say lines. A Draw layer set to **Outline** or **Centreline** draws each dot's outline only. The pen number is the shape's own. Past 50,000 fill lines in a job, dots are outlines only, with a warning.
  - **Engrave** (any profile or none). Only the dots are engraved, not the area: each is hatched with the layer's spacing, angle and crosshatch (rings for **Offset fill**), and **Line + Fill** traces each dot too. A dot no hatch line crosses is one line through its middle along the hatch angle, and is counted. **Line** mode leaves the dots out, and says so. Other shapes on the layer are engraved as without it. Past the limit of hatch lines a region's dots are left out whole, with a warning.
  - A vinyl cutter's or laser's **Draw** layer, and an export with no profile, write the dots as a fill where the file keeps colours (SVG, PDF, PNG; #1078). A format of lines only leaves them out, and says so.
  - Settings: pattern (circle, square, diamond, line), spacing (0.2–1000 mm), angle, smallest and largest dot (mm), tone and **Whole dots only**. A new one has circles 2 mm apart at 45°, 0.4–1.6 mm, a linear tone.
  - A dot's size is a circle's diameter, a square's side, a diamond's diagonal or a line's width. The largest is at least 0.1 mm under the spacing.
  - **Squares and diamonds stand upright in the shape** (the frame's axes), whatever the grid's angle. So that dots keep 0.1 mm apart, a square is drawn no wider than spacing × max(|cos|, |sin|) of the angle − 0.1 mm, and a diamond no wider than spacing × (|cos| + |sin|) − 0.1√2 mm. The stored sizes are never changed or refused because of the angle: the fade runs between the two sizes **as drawn** (each the smaller of the size and that limit), and the fill settings say the largest drawn when the limit applies.
  - **Tone:** Even (every dot the largest size; the smallest is kept but unused), Linear (largest at `from`, smallest at `to`) or Radial (circles about `from`). The handles on the canvas move `from` and `to`, as a gradient's.
  - The grid is laid from the region's frame (as a gradient's, with **Rotate with shape**), so a moved shape keeps its pattern. Spacing and sizes are millimetres and don't scale with it.
  - Dots are cut at the outline, holes and cut-out letters included; what is left under 0.05 mm wide is left out. **Whole dots only** leaves out every dot the outline would cut; lines are always cut, and the tick is kept but ignored.
  - One function makes the dots for the canvas and every export (§8). A region has at most 50,000 dots (a line pattern counts the points it is sampled at) and a file 200,000, counted over its regions in document order. A region over a limit gets **no** dots, and the fill settings and the export checks give the count and a spacing that fits. A region clearly over is refused before its dots are made. Choosing Halftone for a region too large for the usual 2 mm spacing starts it at the smallest spacing that fits, the sizes in proportion, and says so; a stored halftone is never changed (#1055). Dots that were slow to make are not made anew during a drag, only once when it ends. A drag of a setting or a fade handle, or a move of the whole shape, keeps the old picture, and the panel keeps what it said of them, greyed; a drag of a point hides the fills.
  - **What is below shows through the gaps**, as through a see-through fill: on a covering layer too, and a halftone never counts as covering for **Leave out covered lines**.
  - Patterns, mirrors, offsets (**Include region fill**), copy and paste, **Explode** and joined shapes carry it as they carry any fill.
- **Cover layers below (M7, #875).** A tick box on a Draw layer, off by default, set with `SetLayerProps`; the layer's row says "covers". The paint order is in **bands**, bottom first: a ticked layer with a fill starts a new band over what is before it, and each band paints its fills and then its lines. So the layer's own lines stay over its fills, lines on the same layer are never hidden by it, and layers above it are unaffected by it; as they are painted above a cover, their fills also lie over the lines beneath the cover. Only a fill covers: a shape with no fill, and an exported hatch, hide nothing. A wide line is hidden only where the fill lies over it, and a fill, blend mode or opacity below 100 % lets it show through.
- **Leave out covered lines (M7, #877).** A tick box in the Export window, unticked at start, not saved with the drawing, shown when fills above hide part of a Draw line; while unticked the checks say how many lines will still be drawn. Ticked, the hidden parts are left out of the file and of Machine preview; the drawing is not changed. The Machine preview pane has the same box, the one setting, and says **Covered lines are left out** while it is ticked and something is covered (#958). Opaque fills (100 % fill and layer opacity, Normal blend) of the bands above cover as one union; the covering shape's own lines and every Cut, Score, Engrave and drag-knife line are written in full. There are three rules:
  - **What a machine draws** (DXF, plotter output, any export with a machine profile, SVG and PDF included, and Machine preview always): lines stop at the covering shape's edge, whatever the stroke width, trimmed as written, so after a wide stroke has become outline and hatch. The preview's width band stops at the edge too. A line along the edge, or only touching it, stays. In a machine's SVG or PDF, a width profile, nib, brush or inside/outside outline is written as a filled shape and is not trimmed.
  - **A vector picture** (SVG and PDF with no machine profile): the picture does not visibly change (no more than 0.05 mm of gap or added ink), and a line runs on under the cover only as far as that needs. A cut end stops at the cover's edge with a square cap; where the square end would not cover what shows, it runs on until the end, corners included, is wholly hidden, and never further than where the stroke's whole width is inside. When the path has another end that shows, the last 0.1 mm is written as its own path to carry the square cap. A line that never has its whole width inside (along the edge, across a thin cover), a see-through line with another cap than square, and a width profile, nib, brush or inside/outside outline stay as in a picture in pixels.
  - **A picture in pixels** (PNG with no machine profile): a stretch goes only where the stroke's **whole width** is inside, so no notch shows where a wide line runs into the shape. A width profile, nib, brush or inside/outside outline is never trimmed.
  - A hidden end can therefore stay in a plain SVG or PDF; with the box ticked the window says how many lines keep one and that choosing a machine leaves them out.
  - `locus-cli export --leave-out-covered` and the MCP `export` tool's `leave_out_covered` argument do the same, off by default (#931). The CLI writes the count of covered lines to stderr; MCP returns it as `covered_lines`.
  - The count of covered lines is the same for every format: a line counts if a machine's rule would trim it. Dashes that stay do not move.
  - The canvas, Raster preview, GPU blending (ADR 0021), SVG, PDF and PNG follow the same order. SVG names the further fill groups `fills-2` and so on; PDF reopens its per-layer optional content groups. With nothing ticked there is one band and files are byte for byte as before.
  - **Hidden and exported (M7, #1064).** A layer with Export on is written the same whether it is shown or hidden: its joined shapes, fills, dots and holes are all there. A hidden layer still cuts, knocks out and covers nothing on a layer that is shown, so theirs can differ; layers hidden together act on each other as when shown. The canvas, the Regions list and Machine preview leave it out, and nothing stored changes.
  - A hidden layer covers nothing. A layer with export off covers nothing in exports, and still covers on the canvas.
  - **Machine groups move only when a layer covers:** Cut, Score, Engrave and drag-knife lines are then written in the top band, keeping the export order among themselves, so no job cuts before it scores or engraves. DXF and plotter output have no fills and don't change. Machine preview is unchanged.
  - On the canvas a covered line shows while it is pointed at or selected, and clicking still finds it; points, constraint symbols and hidden outlines stay visible. Export checks add one note, "Covered lines will still be drawn by a machine".
  - Changing the layer to another operation keeps the tick, idle, and says so; making it Draw again brings it back.
- Non-destructive boolean result objects (union/subtract/intersect of regions), stored as recipes referencing entity IDs and recomputed on solve.
- **A boolean's result is a real shape (M6, #602, format v43; owner 2026-12-01 and 2026-12-02).** A boolean with a **result** (`Boolean.result`: an outline style and **Keep sources**, off by default) adds its result to the regions, one region per outer loop with its holes, keyed by the boolean (`bounds: [boolean id]`, numbered left to right; booleans and entities share one ID counter, so keys never collide). The result is on its first target's layer and has its own fill, an ordinary region fill, so selection, the Regions list, knockouts, gradients, hatch and paint order treat it as any region. When an edit changes how many pieces a result has (a text turned to Cut out leaves the counter of an "e" as a piece of its own), each piece takes the fill of the piece it was part of, in the edit's undo step, so the numbering can't move a fill. While it exists, its **sources are replaced**: source regions aren't painted, hatched or engraved, and the curves of its shapes (a following boolean's outlines, else the curves stored as removable, below) are cut to what is left of them (owner 2026-12-23, #866): a stretch with a replaced region on either side isn't stroked or cut, a stretch bounding only other regions stays, and a stub bounding no region goes if the curve keeps nothing else. So the **result's outline is always drawn whole**, and whatever crosses, surrounds or shares a side with the boolean doesn't bring its sources back. A side shared with another shape is drawn once, by the outline; that shape still counts as closed. It keeps the side itself where the outline doesn't draw it on that layer (outline hidden, or on another layer). A side on a part a subtract or intersect throws away isn't on the outline, so it goes, and a shape that used it is left open. Where two shapes share a side as two lines, both lose a removed stretch. **The picks are stored (format v54, #866):** the command layer writes `Boolean.picked` at Apply and Edit (a caller's value is ignored), in the same undo step. `removes` holds the outlines of shapes a side held whole and the curves between two areas picked one by one; `targets` and `tools` hold the picked faces as keys in the arrangement of only the curves that bounded them, with the side of each curve they lie on, for #868. A piece split off a stored curve takes its place; a copy, and anything drawn later, is not stored. **Faces that share their curves keep their keys (#868):** they differ only by an index given by position, so after every edit each stored fill, source and pick of such a face is found again, in the edit's undo step: through the transform that carried its curves (move, turn, scale, mirror), else by the side of each curve it lies on and its order along a shared one. Where a face appeared or went and more than one could be meant, a fill takes the nearest and a boolean source is left broken. A boolean that doesn't follow its shapes and has picks takes as sources every face inside its picked areas, whatever has been drawn across them since; a shape drawn wholly inside one isn't one of them (**Fill over holes**, below). Follow shapes turned off stores the followed outlines. A file before v54 stores nothing, so none of its source lines are removed, and the Export checks say to Edit the joined shape and press Apply. A following boolean whose outline an edit replaces adopts only an outline that shares a curve with it, unless none of the old curves is left. **Only those curves ever lose anything: whatever is drawn afterwards is drawn and cut in full**, a hole inside a joined shape included. The one exception is a later line lying along the joined outline, cut once, by the outline; and the outline leaves out the edge a later curve makes (a hole), so nothing is traced twice. Lines and arcs are cut exactly, a Bézier is split (not refitted), dashes start again at a cut, and a letter is never cut. Sources stay editable and drive the result. Keep sources leaves them as they are. **What is replaced is out of reach (#1054):** an area of a replaced source that no result covers, such as a hole cut by a Subtract, can't be hovered, selected or coloured, isn't counted among the regions, and a click there is a click on empty canvas; one already selected leaves the selection when an edit, Undo or Redo hides it. Its lines are selected and edited as ever. While a boolean is set up or edited it is picked as any area, and with Keep sources it is an ordinary one. If a source is missing or the result has no area, nothing is replaced, so a failed boolean never drops geometry from a cut. A boolean may use another's result; they are evaluated in order, and a cycle is refused by commands and on loading. Béziers reach regions as arcs within `EXPORT_TOL`, so a result cut from a Bézier exports arcs, not Béziers. `SetBooleanResult` turns a result on or off, or changes its style or Keep sources, one undo step. **Setting one up:** while its sources are picked, a click picks the region under the pointer, on a curve or inside a letter too; what is kept is outlined and striped blue one way, what is cut away (or added, or kept inside) red the other way, readable over any fill; the panel says what to click next, and **Apply** waits, saying why, until there is something on both sides and something left. Editing a boolean drops sources that no longer exist, to be picked again. Booleans without a result (every file before v43, and MCP or plugin booleans sent without one) keep the earlier meaning: an overlay only, the sources painted and exported as they are.
- **A boolean's picks are whole shapes (M6, #706, 2026-12-15).** Two overlapping rectangles make three regions, but are two shapes. A **shape** is a closed outline of curves joined together on one layer, whatever else crosses it. While a boolean is set up, a click takes the smallest one round the pointer, as all the regions inside it, and hovering shades just that. The rules:
  - An outline entirely inside another is a hole in it, and a shape of its own.
  - A line that only crosses a shape is ignored; one joined to its outline at both ends divides it. Outlines drawn apart that share an edge or a corner are separate shapes, and a path that crosses itself is one.
  - Where shapes overlap, a click takes one not already on the boolean's other side, and of those the smallest. A click on a picked shape drops it; what it shares with another picked shape stays.
  - The regions selected when the boolean is started grow to their shapes too, those that belong to one shape only first.
  - An area with no closed outline of its own (between crossing lines), a letter and another boolean's result are taken alone.
  - The panel's **Single areas** takes exactly the regions clicked, as before #706. Selecting regions for fills always does.
  - A Subtract that takes nothing away says so and can still be applied (#1054). Where some of what is cut away lies apart from what is kept, it warns, while it is set up and on its row. Where all of it lies in holes of what is kept, judged by geometry, it says in ordinary text that this is already a hole and that Apply makes them one shape, only while a new boolean is set up.

  A boolean stores the keys of the regions picked, so saved booleans and the commands MCP and plugins send keep their meaning. The overlap of two shapes pulled fully apart isn't a region, so a boolean of those keys alone reports a missing source, and its shapes are drawn and exported as they are. It recovers when they overlap again.
- **Shapes that weren't picked (M7, #870, format v55; owner 2026-12-23, lead 2026-12-24).** A boolean's result has a **Fill over holes** setting (`BooleanResult.fill_over`, omitted while off; off on every new joined shape; the switch on the boolean's row, one undo step, `SetBooleanResult`). What the picks alone make is the **base**. An unpicked closed shape of the result's layer that lies wholly inside the base, touching its outline from inside included, is a **hole**: with the setting off it is left out of the result, so it is neither painted nor engraved, and with it on the result's fill and engraving cover it (and it knocks out what they cover). **The setting changes paint and engraving only, never which lines are in any file**: a hole's outline is exported as its own layer says, ticked or not, whether it was picked with the shape or drawn later. A hole with a fill of its own shows that fill either way, over the result. While there is nothing the box could cover (no hole, or each hole has a fill of its own throughout) it is greyed and says why, unless it is ticked (#1060). A hole inside a hole is empty with it while the setting is off; each keeps its own fill. **Colour goes by piece.** Lines a boolean hides don't divide pieces; a shape whose outline is switched off still does. So a piece is the faces that only hidden lines part, and every other line that closes off part of a shape divides it, drawn before or after the boolean, inside it or across its outline. A click, the hover outline, the selection and a fill all take one piece: a circle on an inside corner is two, inside and outside. An uncoloured piece inside the result shows the result's fill; outside, it is empty; a hole follows **Fill over holes**. A colour given to a piece beats the result's fill, and a hidden source's fill never shows. The result's own body is coloured as the result; where lines split it, each part is a piece, the joined shape stays one (outline, cutting, engraving, Follow shapes, layer links, its row), and its row in Regions selects every part. A piece of several faces is painted as one area, so a gradient runs across it. A hole that hidden lines split into faces is one piece, and no shape drawn later is ever taken into the picks: not when **Follow shapes** is turned off or on again, nor when a source moves. A hole's lines do what its layer says, and nothing is drawn or cut twice along them; engraving marks no area twice. A shape on another layer is no hole, and on linked layers (**Cut by**, **Layers interact**, **Knocked out by**) a joined shape and its holes paint and engrave as ordinary areas do. An exact copy lying on a picked shape counts as that shape. A boolean from a file before v54 that doesn't follow its shapes has no stored picks, so the setting does nothing to it until it is edited and applied. **Moving or reshaping a shape** (#886, any drawing): when an edit leaves it crossed by different lines, each new piece takes the shape's colour, or, where its pieces differed, that of the old piece it overlaps most, compared in the shape's own frame; one Undo gives back the earlier colours. A file before v55 loads with the setting on where the boolean follows its shapes and no hole was picked with one, and off elsewhere, so it exports the lines it did (a shape drawn inside such a boolean afterwards, painted over but left out of the engraving before, is now engraved too); a fill of a shape inside or across it that was stored but never showed shows from then on.
- **A boolean can follow its shapes (M7, #708, format v48; owner 2026-12-16).** With **Follow shapes** on (the switch on the boolean's row, one undo step, `SetBooleanFollow`), the boolean also stores what was picked: each whole shape as the curves of its outline and of the outlines that are holes in it, and a letter or another boolean's result by its key. After every edit its region keys are worked out again from those outlines, in the edit's undo step, so everything else reads it as any boolean. Pulled apart, a Subtract gives its whole first shape and a Union both shapes; an Intersect is empty, replaces nothing (so both shapes are drawn and cut as they are), and its row and the export check say the shapes don't overlap. A result that is empty for a while keeps its fill.
  - On for a new boolean of whole shapes; off for one made from single areas, where the switch is greyed with the reason; off in every older file and for booleans MCP or plugins send without it. Turning it on needs each side to be whole shapes now. Turning it off keeps the areas it has at that moment.
  - **Holes picked with a shape move with it**; what a shape drawn inside one does, then or later, is **Fill over holes** (above).
  - An outline whose curves an edit replaces (a trim, a fillet, a split in two) is followed to the shapes now standing in its place, each more than half inside the old outline and together covering more than half of it. An outline that is deleted or no longer closed leaves the boolean with no result, its sources drawn and exported as they are, until it is closed again.
- **Convert to shapes (M6, #602; owner 2026-12-08, option A).** A boolean's result becomes plain curves (lines, arcs, circles) in its outline style, with its fill, and the boolean is removed, one undo step. The picture and the cut stay as they were: the source curves it replaces are deleted and the sources' fills cleared; a curve it cuts in part is replaced by new curves for what is left (losing its constraints), and a letter that also outlines something else stays and isn't repeated. With Keep sources the sources stay. Refused, with the reason, for a boolean without a result or with none right now, one another boolean uses (its result, its sources or a region bounded by a curve that would be cut), a locked layer, sources that offsets or patterns are built on, and a hole made by a letter of a text that stays for its other letters: letters never split other shapes, so the message is "Turn on Cut out for the text, or convert the text to curves first".
- **Known tension:** most Rust boolean libs flatten to polylines; DXF/laser output strongly prefers true arcs. Approach: perform booleans on flattened geometry, then **arc-refit** the result (or use `cavalier_contours` for arc-preserving cases). Spike in Milestone 2.
- **Decided ([ADR 0008](adr/0008-booleans-and-arcs.md), 2026-11-05):** `locus-region` owns an exact line/arc arrangement (split at intersections and overlaps with `SOLVER_TOL` snapping, de-duplicate, classify edges by winding number, trace loops, merge pieces on one line or circle). Region detection and booleans share it; no flattening, no refit, no new dependencies. Measured: 15,000/15,000 random cases within tolerance (flatten + `i_overlay` + refit 99.6 %, `cavalier_contours` 98.9 %, failing on shared edges); deviation below 1e-7 mm; minimal arc counts; 28 KB gzipped in wasm32.

---

## 7. Operations & machine output

Layer `operation` enum:
| Operation | Params |
|---|---|
| Cut | kerf width, inside/outside/none compensation, pass count (metadata) |
| Score | — |
| Engrave (fill) | hatch spacing, hatch angle, crosshatch; **mode** (M5, #455, format v20): **Fill** hatches the inside without the outline, **Line** traces the outline only (the edge mark; Score marks an edge too), **Line + Fill** does both, **Offset fill** fills with concentric rings the spacing apart. Engrave layers saved before v20 hatched and kept the outline, so they migrate to Line + Fill and export unchanged; new Engrave layers start as Fill, as in LightBurn. **Overlaps** (#455): **Even-odd** (default, LightBurn's) leaves overlaps and shapes inside shapes empty, so holes and crossing overlaps are not engraved and an island in a hole is; **Union** engraves overlapping shapes as one area. Open paths can't be filled and are always kept. Fill is the machine operation, so a region's visual fill (§6.3) doesn't turn it on or off. |
| Draw (plotter) | — **M5 (format v13):** pen number and pen width are each object's style (§4), not layer parameters (owner decision 2026-11-13, #287, [ADR 0017](adr/0017-fusion-style-ui.md)). An object's pen width drives its stroke-edge preview and stroke-edge dimensions (ADR 0014) and its exported stroke width. |
| Drag-knife (vinyl) | blade offset (swivel arcs at turns over 10°) |
| Reference | never exported |

**Stroke styles (M6, #428, format v25).** Cut, Score, Engrave and Drag-knife layers have a **Stroke styles** setting. **Centreline** (the default, owner 2026-11-24) cuts or marks each object's path and treats line styles as visual. On **Styled**, an object with a line style follows its strokes: dashes are cut or marked one by one (a perforation, #427), extra strokes are cut in parallel along their offsets (#429), and a width profile is cut as its outline (#426). Plain objects, however wide, keep their centreline (owner decision 2026-11-25). Width, caps and joins alone don't count, so a widened plain line still cuts once. Machine preview marks the paths that follow styled strokes with a halo. Kerf, blade offset and hatch then apply to what is cut. The switch is in the layer's Inspector, on each machine layer's row in the Machine preview legend, and in the Style section for a selection on one machine layer (#502). Draw layers ignore it ([ADR 0019](adr/0019-line-brush-fill-styles.md) decision 4).

Machine profiles (M4, #236): a profile bundles an export format (an exporter id), a colour per operation, display units, the bed (size and origin corner) and default operation parameters. Built-in presets are compiled in: LightBurn (SVG, DXF), Cricut Design Space (SVG, per-shape styles), Silhouette Studio Basic (DXF R12; Cameo 12" and 24" mats), Silhouette Designer+ (SVG), generic HPGL (via the HPGL exporter plugin) and generic SVG / DXF. The laser bed defaults to a generic 400 × 400 mm and is editable. User profiles are JSON in app settings; one profile can be exported or imported as a standalone `.json` file (imports are untrusted: size-bounded and validated). A document stores only the selected profile id (§10, format v11).

**Per-document machine (M5, #419).** Each profile also names its **machine kind**: laser cutter, pen plotter, vinyl cutter or generic (profile JSON field `machine`, default generic). The kind decides what layers can be:

| Machine | New layers | Operations offered |
|---|---|---|
| Laser cutter (LightBurn presets) | Cut | Cut, Score, Engrave, Reference |
| Pen plotter (HPGL preset) | Draw | Engrave (pen hatch), Draw, Reference |
| Vinyl cutter (Cricut, Silhouette presets) | Drag knife | Score, Draw, Drag knife, Reference |
| Generic (generic SVG / DXF, no profile) | Draw | all |

A new layer also gets the profile's default kerf or blade offset. A layer whose operation the machine doesn't run keeps it, and its picker still lists it. The document's profile is chosen from the app bar (next to the document name), File ▸ Machine profile, the Inspector's Document section or the export dialog. Choosing one is a single undoable `SetProfile` (§11). It **never rewrites layers silently**. If some layers don't fit the machine, the app lists them with the operation each would get: the same operation if offered, Cut ↔ Drag knife for a through-cut, otherwise the machine's default. Accepting changes them all as one undo step. The profile's bed (size and origin corner) is drawn on the canvas, and Machine preview uses the profile (§8).

**Machine preview (#423).** The preview draws every exported layer's machine result over the sketch. It comes from the same `prepare_for` call, with the document's profile, that the exporters use:
- Cut: the kerf-compensated path with a band of the true kerf width (#224).
- Drag knife: the blade-offset path with its swivel arcs.
- Engrave: the outline and its hatch.
- Score: the hairline.
- Draw: each object's stroke at its pen width.

Each is tinted in its operation's editor colour, and a legend lists every layer's operation (#420). When the preview adds nothing, the legend says why. Examples: no machine profile; nothing exported; a Cut layer without kerf compensation; a Drag knife with no blade offset; "Draw layers have no machine compensation".

**Job placement (M5, #443).** Machine preview is a dockable pane, and it can also float in its own window; the View toggle opens and closes it. It shows the profile's bed at true proportion, with:
- its 10 mm grid;
- the origin corner;
- the machine paths, as above;
- the job's bounding box, dashed just outside it and labelled **Overall size** (#707), red when it leaves the bed.

The legend and the "why" notes sit below the bed. The canvas keeps the tinted paths but no longer has the legend box.

The user places the job in one of these ways:
- Drag it. It snaps, within 8 points, to the bed's edges and centre on each axis, which includes the corners.
- Type **X / Y**: the distance from the machine's origin corner to the job's nearest corner, positive into the bed, in the display units.
- Press **Centre** or **To origin**.
- Press **Unplace** to clear the placement.

Each change is one undoable `SetPlacement`. The placement is a document offset in mm, stored in the file (§10, v18), bounded to ±20 m and finite. It applies only when the profile has a bed. The canvas draws the bed moved back by that offset, so the sketch stays where it was drawn. The pane says when the job doesn't fit: either larger than the bed, or reaching past an edge, and by how much. The export dialog shows the same bed view with the same controls.

---

## 8. Export pipeline

```
Document → Solve → Collect exportable geometry (exclude construction, reference, export_enabled=false)
        → Apply operation transforms (kerf/blade offsets, hatch fills, text → geometry)
        → Validate → Order/optimise → Write format
```

### Validation (blocking errors vs warnings, all reported in a pre-export panel)
- Open paths on Cut layers (error)
- Self-intersections and crossings on Cut, Drag knife and Score layers (warning), one per layer with the number of crossings; Draw, Engrave and Reference layers have none (#900). A gradient's hatch lines end on the outline by design and are not checked (#777)
- Duplicate / overlapping segments → double cuts (error, offer auto-merge)
- Zero-length / degenerate segments (auto-remove, report)
- A joined shape from a file before v54, whose original lines are all exported (warning, #866; gone after Edit then Apply)
- A broken joined shape, with what will be cut in its place (warning, #868)
- Geometry outside machine bed (warning, when profile has bed size)
- **Overriding blocking errors (#809):** the user can export anyway, in any format: the app's **Export anyway** tickbox (off each time the dialog opens and whenever the format or the errors change, with the errors still listed and a plain line on what can go wrong on Cut layers), and `--force` in `locus-cli`. One rule in `locus-export` (`stops_export`) decides it. Failures to write a file are not validation errors and cannot be overridden. MCP export keeps its own `force` argument and approvals (§16.4).
- **Gradients as (#649):** SVG, PDF and PNG export asks, for the whole file and only when it has gradients, **Gradients as: Gradient / Hatch lines / Both**, kept between runs (default Gradient: each gradient as its own settings say, #599). **Hatch lines** writes each gradient as the lines of its own hatch settings (the lines the Machine view shows, #620), in place of the gradient; **Both** puts the lines over it. A gradient with no hatch settings stays a gradient in every choice, and the dialog says how many ("2 gradients have no hatch settings and stay as gradients"); a gradient too dense to hatch is reported as before. PNG draws the lines at the export's resolution. The CLI takes `--gradients gradient|lines|both` and prints the same note as a warning. Other formats and machine profiles are unchanged (a pen plotter always gets lines).
- **Halftones (#1043):** SVG and PDF write each region's dots as **one compound path** of real shapes (no clip path), in the fills, and PNG paints them. A halftone's **dots as a fill** are left out of machine layers (with the message a fill gets, §6.3), of DXF, plugin formats and every machine profile whose format holds lines only (each says so), and are never written as a solid fill. A machine profile whose file keeps a Draw layer's colours (SVG, PDF, PNG) keeps its halftones too, as the same dots (#1078); the bed pictures show lines only and say so. **Holes** (§6.3) are lines on their layer, so every format and machine profile has them, circles as circles; they are written before the layer's other paths, in rows gone back and forth, the regions nearest first, and Machine preview shows them. The layer's other lines that cross a hole are a warning; holes aren't compared with each other. Over 1,000 holes the export warns, with the count and the length of cutting, and never blocks. A pen's and an engraver's marks are placed with the holes: they are never joined, merged, reordered or checked as drawn lines are. MCP's export and validate report the holes' and marks' notes and every halftone or colour left out.

### Optimisation
- Cut order: inner contours before outer containing contours.
- Path joining to minimise pen lifts / travel; nearest-neighbour travel ordering (v1), improved heuristics later.

### Formats
- **SVG** — plain SVG 1.1, mm units via `viewBox` + `width/height` in mm, one `<g>` per layer with operation encoded in `id`/`data-*` and stroke colour. Test against Cricut Design Space and LightBurn import.
- **PDF** — vector, true scale, one optional content group per layer. **Compression (#1045):** the page content and the form objects are compressed with FlateDecode (PDF 32000-1, 7.4.4); a stream that would not shrink is written plain. The same input gives the same bytes, and the drawing looks the same. A PDF opens the export dialog before anything is written, as a PNG does (File ▸ Export ▸ PDF… included; SVG and DXF still go straight to the save dialog when there is nothing to report). The dialog has **Compress the file (smaller)**, for PDF only, ticked by default and kept between runs. `locus-cli export` and `plugin run`, and MCP `export`, compress by default; `--no-compress` and `"compress": false` write plain streams. The `locus-export` registry's own PDF writer stays plain: a caller asks for compression.
- **DXF** — **R12** default for compatibility (LINE, ARC, CIRCLE, LWPOLYLINE-free path where needed), layers preserved, units = mm. Optional newer DXF later.
- **HPGL** — v2 / optional.
- **PNG** — raster image of the export geometry (#332): resolution as DPI (default 300) or pixel width, transparent or white background, the whole sketch or the selection, one file per layer like the vector formats. Same paint as SVG (§7); strokes under a pixel draw one pixel wide. Rasterised in `locus-export` with `tiny-skia` (no SIMD, so wasm32 builds); image size bounded (20 000 px a side, 100 MP). Also `locus-cli export --format png [--dpi n | --width-px n] [--background transparent|white]`.

**Default profile (#419).** Every export starts from the document's machine profile: the export dialog preselects it, a direct format export (File ▸ Export ▸ SVG…, PNG…) still applies its colours, hairlines and bed check, and `locus-cli export` uses it when no `--format`, `--profile` or `--profile-file` is given. The CLI knows only the built-in presets, so a document whose profile is a user profile needs `--profile-file`. **Placed jobs (#443):** when the document has a placement and the profile a bed, `prepare_for` moves the design by the placement (after the operation transforms, before validation, so the bed check sees the placed job) and sets the page to the whole bed, for every writer and for per-layer files. Without a placement the page is the design's own bounds, as before.

**Page bounds include strokes (#450).** The SVG, PDF and PNG page is the *visual* bounds: the geometry plus half of each path's stroke width (the hairline on machine layers, the object's width on Draw), so a thick stroke is never cut off at the edge. Coordinates are measured from an anchor: the frame when there is one (the #443 bed, or the whole design's page for per-layer files), otherwise the visual bounds. Padding that reaches past the anchor is written as a negative `viewBox` origin (SVG) or a `MediaBox` origin (PDF), so a placed job keeps its coordinates. Per-layer files share the whole design's page. Caps and joins are included (M6, #428): square caps and miter tips grow the bounds, without expanding the stroke. On Draw layers SVG writes `stroke-linecap`, `stroke-linejoin` and `stroke-miterlimit`, PDF `J`, `j` and `M`, and PNG draws them; an inside- or outside-aligned stroke is written as its filled outline. Dashes (#427): SVG `stroke-dasharray` and `stroke-dashoffset`, PDF `d` and PNG dashes for exact patterns; corner-aligned patterns, DXF and plugin formats (HPGL) get one path per dash, so a plotter lifts the pen between dashes. Extra strokes (#429) are written as paths of their own, in their own colour, width and pen. A width profile (#426) is written as its filled outline, its sides as cubic Béziers (SVG, PDF, PNG); DXF and HPGL keep the centreline on Draw layers, as for caps and joins. A calligraphic stroke (#430) is written the same way, and a Styled machine layer follows its outline. DXF has no page and is unchanged. This applies with or without a machine profile. With no bed, the page is simply the visual bounds. With a bed, a Draw object whose line sits inside the bed but whose pen reaches past its edge gets an "outside bed" warning, naming the stroke. The page grows to show the stroke instead of clipping it, and the Machine preview pane says the job doesn't fit. A machine layer's hairline is a file convention, not a real width, so a cut touching the edge stays inside.

Export is always one-way. Native file is the source of truth.

---

## 9. Text

- **Single-line fonts** (Hershey, EMS/SVG single-stroke) for plotters/engraving — required v1-ish (Milestone 3).
- Outline TrueType/OpenType → geometry for cutting.
- Text ships in core (`locus-text`), not as a plugin: it must work on the web, where plugins aren't available yet, and it's a live constrainable entity ([ADR-0009](adr/0009-plugin-api.md), decided in M2).
- Text entity has a constrained baseline/anchor (can be constrained like any entity, e.g. centred on a region).
- Bundle only fonts with compatible licences (OFL/public domain).
- Representation, caching and font references: [ADR-0012](adr/0012-text-entity.md). Documents store the font *reference* and the cached geometry, never the font file; user fonts and (desktop only) system fonts are resolved by the app shell.
- **System fonts (M6, #477):** the desktop lists installed fonts by asking the OS: DirectWrite on Windows, Core Text on macOS and fontconfig on Linux, with the font-folder scan as the fallback. Fonts the OS registers for the session, such as Adobe Creative Cloud fonts, are included while they are activated. A face is stored as its family name (regular) or "Family Style". Font files are read, never copied or embedded, and their paths are never logged ([ADR 0019](adr/0019-line-brush-fill-styles.md) decision 7).
- Outline glyphs whose contours overlap (common in variable fonts) are unioned into one outline when laid out, so a cutter never cuts through a letter (#222).

---

## 10. Native file format

- Extension: `.lcs`; `.locus`, the first one, is still opened and saved (#943). The contents are the same, so either can be renamed to the other. A new drawing is saved as `.lcs`; a drawing opened from a `.locus` file keeps writing that file.
- Human-readable **RON** for clean git diffs and easy debugging ([ADR-0004](adr/0004-file-format.md); JSON only as an export view).
- Top-level: `format_version`, `units`, `next_id` (ID counter, [ADR-0003](adr/0003-entity-ids.md)), `parameters`, `layers`, `entities`, `constraints`, `booleans` (boolean recipes over region keys, format v3, #123; regions themselves are derived and not stored), `view` (optional, can be ignored by diff tools).
- Entities carry their style (format v13, #287): omitted while it is the default, so points and unstyled curves add nothing to the file.
- Text entities (format v9, #179) store content, a font reference and the laid-out geometry, so a file opens and exports without the font ([ADR-0012](adr/0012-text-entity.md)).
- Text letter spacing (`tracking`, mm; format v14, #222) is omitted while zero, so older files load unchanged.
- Region fills (`region_fills`, region key → fill and opacity; format v19, #451) are omitted while empty. Loading an older file moves each object fill onto the regions whose outer boundary that object formed, at the object's opacity, then clears the object fills.
- Engrave `mode` and `overlap` (format v20, #455). An Engrave layer without them reads as Line + Fill with even-odd overlaps, which is what it exported before.
- Region keys (fills, boolean recipes) name per-layer regions from format v21 (#457). The shape of the file is unchanged; an older file's keys that named a face cut by another layer are moved on load.
- Reference images can be turned (format v22, #463): `ImagePlacement.rotation`, radians counter-clockwise about the image's centre, in -π..=π and omitted while 0. An older image reads as unturned.
- Reference images can have non-square pixels (format v23, #463): `ImagePlacement.mm_per_px_y`, the pixel height in mm, omitted while it equals `mm_per_px`.

- A timeline feature can be suppressed (format v24, #446): `Recipe.feature_suppressed`, omitted while false. The timeline's feature order (format v26, #446): `recipe_order`, omitted while features are in creation order.
- Line styles (format v25, #428): `Style.line` (cap, join, align) and `Layer.stroke_styles` (Centreline or Styled), each omitted at its default, so an older file reads with round caps and joins and centreline cuts.
- Gradient region fills (format v28, #436): `RegionFill.gradient` (kind, ends and stops in the region's unit frame, machine result, `rotate_with_shape`, frame angle and flip), omitted while the fill is solid. The shape is v27's; the version stops an older build from dropping the gradient.
- Dash patterns (format v27, #427): `LineStyle.dash` (`pattern`, `phase`, `align`), omitted for a solid line. A file whose pattern is empty, odd, over 8 pairs, negative or all zero is refused.
- Multi-strokes (format v29, #429): `LineStyle.extra`, a list of `{ offset, width, colour?, pen?, dash?, cap? }`, omitted while empty; more than 15, or a value out of range, is refused.
- Width profiles (format v30, #426): `LineStyle.profile`, `{ points: [{ t, left, right }], seed? }`, omitted while unset; fewer than 2 or more than 64 points, positions out of order or not running 0 to 1, or a factor outside 0–20 is refused.
- Brushes (format v32, #430): `brushes`, `{ id: { name, uid?, kind: Calligraphic { angle, roundness, size, variation? } } }`, and `LineStyle.brush`, `{ brush: id, scale?, flip_along?, flip_across?, seed? }`, both omitted while unset. More than 256 brushes, a number out of range or not finite, a name over 64 characters or a reference to a brush the document lacks is refused. Brush ids come from the shared counter. A v31 file has no brushes.
- Pattern options (format v33, #536): `Recipe.include_fill`, omitted while false, and `include_style`, omitted while true, so an older file's patterns stay as they were.
- Letter regions (format v34, #538): `TextData.create_regions`, omitted while false. With it on, each closed outline of the text is a region (§6.3) with its counters as holes, keyed by the text and the outline's place in it; letters stand apart from other shapes' regions and from each other, and are painted over them. Stored fills follow their letters when the words change. At most 2 000 outlines in one text; single-line fonts have none.
- Layer blending and links (format v35, #459): `Layer.blend`, `opacity` and `regions { cut_by, knockout_by }`, and `layers_interact`, all omitted at their defaults. An opacity outside 0–1, a link to a missing layer or to the layer itself, or links out of order are refused.
- Mirror and offset options (format v36, #563): `include_fill` and `include_style` on mirrors, `include_fill` and `offset_style` (omitted while unset) on offsets.
- Hatch lines (format v40, #599): `Gradient.hatch_always`, omitted while false. With it, a hatched gradient on an exported Draw layer is written as its lines in SVG, PDF and PNG too, in place of the gradient; otherwise lines are written only where the machine or the format needs them.
- Artwork brushes (format v39, #431): `BrushKind::Art` with its artwork, at most 2 000 pieces.
- Pattern brushes (format v41, #433): `BrushKind::Pattern` with a side tile and optional corner and end tiles, at most 10 000 tiles a path.
- Scatter brushes (format v42, #432): `BrushKind::Scatter`, its numbers fixed or ranges drawn from the use's seed, at most 10 000 copies a path.
- Boolean results (format v43, #602): `Boolean.result` (outline style, Keep sources), omitted while `None`, and region fills keyed by a boolean. Older files load with no result, so their output is unchanged.
- Booleans that follow their shapes (format v48, #708): `Boolean.follow` (per side, outlines as curve IDs with their holes, or a letter's or result's region key), omitted while `None`; bounded to 200,000 curve IDs. No boolean in an older file follows.
- Scaled-offset constraints (format v49, #648): a new `ScaledOffset` constraint kind, `factor` finite and at most 1000 either way. Older files have none.
- A line's own brush settings (format v51, #625): `BrushUse.tweaks`, the settings of its brush that this line has for itself (a nib's angle, a scatter brush's spacing, and so on), each omitted while it follows the brush and bounded as the brush's own. The document puts them over the brush when it resolves the use, so drawing, export and expanding agree. Older files have none.
- More brush settings (format v52, #625): `BrushKind::Art.taper` (`{ start, end }`, shares of the path's length, 0 to 1), `BrushKind::Pattern.offset` (mm to the path's left, at any brush size) and `mirror`, and `BrushKind::Scatter.side` (`Left`, `Right`, `Both`). Each is omitted while unset, so older brushes draw as they did; a `.locusbrush` file with one is version 5.
- A pen's pressure (format v53, #688): `LineStyle.pressure`, the force a pen gave along a painted stroke as 2 to 64 points `{ t, value }` (`t` by length along the whole stroke, 0 first and 1 last, sorted; `value` 0 to 1), omitted while unset. It is kept per stroke like the width profile, so one painted stroke's curves share it, and is only read by a nib set to **Pen pressure**. Anything else out of range is refused. Older files have none.
- Scatter colour jitter (format v44, #622): `BrushKind::Scatter.jitter` (`Random { hue, saturation, lightness, any?, each }` or `List { colours: [{ rgb, weight }], order }`) and `max_colours`, both omitted at their defaults (Off, 64). Hue ± over 180°, saturation or lightness ± outside 0–1, an empty list or one over 64 colours, a weight outside 1–100 or Max colours outside 1–1024 is refused. A `.locusbrush` file with jitter is version 4. Older files have no jitter.
- SVG picture sources (format v45, #682): `RefImage.svg`, the SVG a picture was drawn from, as plain text, omitted while unset. Over 8 MB is refused by commands; on opening, one over 8 MB or failing the SVG-picture checks (§7) is dropped with a note and the picture keeps its PNG. Older files have no SVG.
- Hidden outlines (format v46, #698): `Style.stroke_off`, omitted while false (§4). Older files show every outline; an older build refuses a v46 file rather than draw an outline the user hid.
- Kept overlaps (format v47, #619): the document's `keep_overlaps`, omitted while false (§4). Older files open with merging on, so a see-through path whose style changes along it loses its darker joints; nothing else looks different.
- Plotted strokes (format v38, #578): `Layer.plot_fill`, omitted at its default.
- Cut-out letters (format v37, #564): `TextData.cut_out`, omitted while false. With it, the regions behind the letters on their layer lose the letters from their areas (fills, booleans, gradient hatch); counters stay the shape's, and the shape stays one region under its key, so fills never move. An Engrave layer's own hatch is unchanged: its Even-odd overlap already leaves letters inside a shape empty.
- The job's placement on the machine bed (`placement`, an offset in mm; format v18, #443) is omitted while unset, so a v17 file migrates unchanged.
- Stores **solved positions** as well as constraints so files open instantly and degrade gracefully if a solve fails.
- Versioned migrations in `locus-doc` (`v1 → v2 …`), tested with fixture files.
- Deterministic serialisation (stable ordering) so unchanged documents produce identical files.
- Desktop recovery copy (#928): while a drawing has unsaved changes, a copy is written to `recovery/` in the data folder 5 s after the last change and at least every 30 s while changes keep coming, never during a drag; large copies are written further apart, so that writing stays under about 1 GB an hour. Each embedded picture, and its SVG source, is written once beside the copy and named by it (#935), so only the drawing is rewritten and counts towards that; a picture that is missing or cut short costs only itself, and the copy is then kept. It is removed on save, on "Don't save" and on a clean close; a copy left by a Locus that died is offered at the next start and never deleted unasked (Discard asks again). Opening one never replaces a drawing already open: it gets a window of its own. It stays on the computer.
- An offset of a joined shape (format v57, #939): an offset recipe's `of` names the boolean; omitted for an offset of curves.
- Ends that stop short of a Bézier (format v58, #1010). A line or arc end within 0.002 mm of a Bézier's arcs closes an area with it, for area search and what derives from areas only; no drawn or exported line changes. Loading an older file that has fills or booleans and an end that now joins gives each newly closed part the fill of the area it came out of, so the drawing looks, prints and cuts as it did. A boolean whose result or replaced lines closing those ends would change is marked `old_search` (written only when on) instead: **short ends stay open on its layer, and on the layers that work with it (§8), until the boolean is picked again (Edit, or a new one over its result) or removed.** The newly closed parts then take the fill they lie in, in the same undo step. Moving, dragging or recolouring does not clear it; copies and inserted drawings keep it.
- Spacing as a percentage on a pattern on a path (format v59, #755, §6.2.1): a third kind of spread; files without it read unchanged.
- Halftone region fills (format v60, #1043): `RegionFill.halftone` (pattern, spacing, angle, sizes, tone, `from`, `to`; `whole_dots`, `rotate_with_shape`, `frame_angle` and `frame_flip` omitted at their defaults). Files without it read and export unchanged.
- Halftone holes (format v61, #1043): `Halftone.cut_holes` (omitted while off) and `Halftone.keep` (omitted at 0.5). v60 files read and export unchanged.

**Colour schemes (M7, #623).** A scheme is a named set of named colours in the user library (ADR 0020), not part of a drawing; using one of its colours copies the colour, as one undo step. **Make a scheme** opens a window of its own (not modal, so the drawing can be clicked), holding a colour wheel (hue round it, strength from centre to rim) that has a point for each colour, a **Dark … Light** slider, the colours with their hex codes, a name and **Save scheme**. It starts from a colour, the selection or the colours the drawing shows. A rule (**Opposite**, **Neighbours**, **Three spaced**, **Four spaced**, **Light to dark**) keeps the points in step as one is dragged or typed; **Move each freely**, which the selection and drawing start with, moves one alone. Greys keep their hue for when a point is dragged out again. Of more than 16 colours the wheel shows the 16 most used and the chosen one. Near-identical colours are joined, a scheme holds 256, the library changes only on **Save** and the drawing never (#1085).

---

## 11. Undo/redo

- **Architectural requirement (from M1):** every mutation goes through a **serialisable command API** in `locus-doc` (serde-derived, schema-describable). The GUI, CLI, plugins and MCP server are all just clients of this API. Never mutate the document from UI code directly — retrofitting this later is what makes MCP/automation painful.
- Command pattern in `locus-doc`. Every user action = one command; compound commands for multi-step ops (fillet, layer delete, pattern).
- Solver results are not part of command state; re-solve after undo/redo.

---

## 12. Decisions (resolve in Milestone 0)

Status as of 2026-11-04. Items marked **Spiking** or **Open** close with an ADR in `docs/adr/` containing measured results (see [`docs/adr/README.md`](adr/README.md)); ADR numbers are assigned when each ADR is written.

1. **GUI framework** — **Decided** ([ADR 0001](adr/0001-gui-framework.md)): `eframe` 0.35 + `egui_dock` + `wgpu`. Faster, ~⅓ the binary, ~½ the web download and build time of Bevy 0.17 + `bevy_egui`; owner's hand test agreed.
2. **Canvas renderer** — **Decided** ([ADR 0001](adr/0001-gui-framework.md)): framework-native egui painter first (1.07 ms / 5 000 lines); a `wgpu` paint callback (0.38 ms) is the upgrade path; `lyon` reserved for fills/hatching.
3. **Solver backend** — **Decided** ([ADR 0007](adr/0007-solver-backend-without-paste.md), superseding [ADR 0002](adr/0002-solver-backend.md)): Locus's own sparse Levenberg–Marquardt solver behind the `locus-solver` `Solver` trait, with its own sparse LDLᵀ and Jacobian-rank DOF/redundancy analysis. `ezpz` was dropped because its `faer → gemm/pulp` tree needs `paste` (RUSTSEC-2024-0436). SolidCraft stays a behaviour reference (§18), not a dependency.
4. **Entity ID scheme** — **Decided:** document-scoped monotonic `u64`. [ADR-0003](adr/0003-entity-ids.md).
5. **RON vs JSON** for the file format — **Decided:** RON. [ADR-0004](adr/0004-file-format.md).
6. **App name** — **Decided:** Locus (§0).
7. **Plugin licence exception wording** (see §15.6) — **Decided in principle:** the exception will exist and the licence split is as §0. Wording drafted in [ADR-0006](adr/0006-plugin-licence-exception.md); **legal review outstanding** before the first public release (#83).
8. **MCP SDK version + MCP spec revision** (see §16) — **Decided** (desktop-only): `rmcp` 3.8, MCP revision 2026-07-28 with 2025-11-25 fallback. [ADR-0005](adr/0005-mcp-sdk.md).
9. **Toolchain** — **Decided:** Docker dev container + native macOS CI runner, no host Rust toolchain (§0).
10. **Web hosting & browser storage** — **Decided:** GitHub Pages; open/download + OPFS/IndexedDB autosave (§0).
11. **Packaging formats** — **Decided:** see §0 and M4 (§13).
12. **Booleans that keep arcs** (§6.3, M2) — **Decided** ([ADR 0008](adr/0008-booleans-and-arcs.md)): Locus-owned exact line/arc arrangement in `locus-region`; `i_overlay` + refit and `cavalier_contours` measured and not chosen.
13. **Offsets that keep arcs** (§6.2, §7, M3) — **Decided** ([ADR 0010](adr/0010-offsets.md)): Locus-owned offsets on the ADR 0008 arrangement (bands + corner discs/kites, one boolean); 6,000/6,000 random cases exact vs `cavalier_contours` 5,995 (wrong by up to 1.5 mm where offsets touch exactly); no new dependencies.
14. **Browser plugin runtime** (§15, M4) — **Decided** ([ADR 0016](adr/0016-web-plugin-runtime.md)): run the component's core module in a dedicated Web Worker (empty imports, memory maximum ≤ 256 MB, terminated on timeout), with the canonical ABI of `locus:plugin@1.x` in Rust in `locus-plugin-host`. wasmtime + Pulley compiled to wasm was measured and doesn't run (Cranelift needs `std::time`; +4.3 MB); jco not chosen (generated JS, same limits). The web host has no fuel budget; the timeout bounds every call.
15. **Fusion-style UI** (§6, §11, M5) — **Decided** ([ADR 0017](adr/0017-fusion-style-ui.md), #293): the layout, marking menu, shortcut map and tool model in [`docs/ux/m5-design.md`](ux/m5-design.md), on an action registry, a tool trait and `Canvas` split into state plus views (#294). Owner approved design revision 3 on 2026-11-13; constraints use symbols with no letter keys.
16. **solidcore kernel** (§3, M5) — **Proposed** ([ADR 0018](adr/0018-solidcore-kernel.md), #153): stay on `locus-solver` / `locus-geom`. solidcore is a 3D B-rep kernel with no constraint solver; licences pass `deny.toml`, but its git-only source fails `sources`. Needs the owner's approval before anything changes.
17. **Line, brush and fill styles** (§4, §6.3, §7, §8, §10, M6) — **Proposed** ([ADR 0019](adr/0019-line-brush-fill-styles.md), #425): style model, `locus-stroke` expansion engine, machine output per style, history/timeline, layer blending and interaction, OS fonts and auto trace; design in [`docs/ux/m6-design.md`](ux/m6-design.md). Spikes S1–S5 measure the open engine choices before their tickets. S1–S3 ran on 2026-11-24 (results in the ADR): variable-width outlines keep cubic Béziers, with biarcs only for cleanup and arc output; calligraphic sides use the nib's support point; the canvas draws cached sampled meshes. Owner answers of 2026-11-24 are in §0. Needs the owner's sign-off of the mockup before any M6 feature is built.
18. **Portable user library** (§7, §10, §16.4, M6) — **Decided** ([ADR 0020](adr/0020-portable-user-library.md), #571): one `.locuslib` JSON file, item keys that survive renames, unknown kinds kept, bad items skipped and counted, an item-by-item merge for a shared folder. Owner answers of 2026-12-02 are in §0. Step 1, `locus-export::library`, is built. Step 2 is built: `library.locuslib` in the data folder (localStorage on the web) with 5 backups, the move of gradient presets and brushes out of the settings at first start (the old keys left frozen), and the merge on focus and before every write.
19. **Screen readers on the web and Linux** (§3, §2, M7) — **Decided** (owner, 2026-12-23, [ADR 0024](adr/0024-screen-readers-web-and-linux.md), #642): on the web, Locus builds its own hidden ARIA copy of egui's accessibility tree, switched off until the user turns it on; `egui-web-accesskit` was not tried. On Linux the shim stays until AccessKit moves to zbus 6 (#761). Nothing has been tried with a screen reader.
20. **Searching for areas again only around an edit** (§6.3, M7) — **Accepted**, stage 1 built ([ADR 0025](adr/0025-incremental-region-search.md), #811): each layer's curves are kept in groups that cannot affect each other, and an edit searches again only the groups it reaches; the result must equal a full search, which stays as the test oracle. The owner approved building it in two stages on 2026-12-23: adding shapes, then moving, reshaping, deleting, undo and redo.

---

## 13. Milestones

**M0 — Spikes & scaffolding**
- Workspace, CI (fmt, clippy, test, `cargo-deny`, `wasm32` check of core crates), licence headers, CLA config.
- Docker dev container (Linux build/test, Windows cross-compile, `wasm32` + `trunk`); native macOS runner in CI.
- Solver spike (pure-Rust candidates, §3): solve a fixed test sketch (rect + filleted corners + circle concentric to arc + dimension); measure drag re-solve time at 500 entities, natively and in `wasm32`.
- GUI spike, both stacks (§12.1): pan/zoom canvas at mm scale, draw lines, hit-testing — on desktop **and** in the browser.
- Web build skeleton: `trunk` build of the GUI shell, deployed to GitHub Pages from CI.
- Decision record for each §12 item (`docs/adr/`).

**M1 — Core sketcher**
- Points, lines, circles, arcs; geometric + dimensional constraints; live solve on drag; DOF display; conflict detection.
- Native save/load; undo/redo.
- Plain SVG export (no validation yet).
- Web: the M1 sketcher runs on GitHub Pages, with browser open/download of `.locus` files and OPFS/IndexedDB autosave.

**M2 — Layers, regions, export**
- Layers with operations and the §4 rules (lock/delete checks).
- Region detection; booleans with arc refit.
- Validation pipeline; SVG/PDF/DXF R12; cut ordering.
- **Plugin API design** (WIT draft + ADR). Internal exporters written against the same `Exporter` interface so the boundary is proven before it's public.

**M3 — Production features**
- Fillet/chamfer/offset/mirror/patterns; parameters & expressions.
- Kerf/blade offsets; hatch fills; single-line + outline text.
- Bézier pen tool with limited constraints.
- **Plugin host v1**: generators, modifiers, exporters (§15). Two first-party example plugins (finger-joint box generator, HPGL exporter) + Rust guest SDK + template repo.

**M4 — Polish**
- **MCP server** (§16): stdio + localhost HTTP, read/write scopes, approval UI, preview rendering.
- Plugin importers + validators; plugin manager UI (install from file, enable/disable, view granted capabilities).
- **Browser plugin runtime** epic (run `.locusplugin` components in the web build, with the desktop's limits; [ADR 0016](adr/0016-web-plugin-runtime.md)). Moved here from "after M4" by the owner, 2026-11-11.
- Machine profiles, stroke-edge constraints, bed bounds, import reference geometry (SVG/DXF as locked reference layer).
  - Raster references (M5, #390): PNG and JPEG images on their own locked Reference layer, drawn under the sketch at their own opacity and never exported. The document keeps the original file (base64, format v16); files are bounded (32 MB, 16 384 px a side, 64 MP, 64 images) and decoded with `image`'s pure-Rust PNG and JPEG codecs, refusing damaged files without panicking. **Larger images (M6, #533)**, up to 32 768 px a side, 256 MP and 128 MB, import after asking as a downsampled copy (at most 8192 px a side and 32 MP) of exactly the same real size; the original isn't kept, and the stored copy is within the limits above, so the format is unchanged. PNGs are downsampled row by row; an interlaced PNG past 64 MP is refused. Every refusal says whether it is the size or damage. **More formats (M6, #630)**: BMP, TIFF, WebP and GIF are read with the same pure-Rust `image` codecs (within the same limits, with a decoder allocation cap) and stored as a lossless PNG copy, so the format is unchanged; an animated GIF or WebP keeps its first frame and says so. **SVG as a picture (M6, #673)**: INSERT ▸ Insert image… also takes an SVG and draws it once, with `resvg` (MIT / Apache-2.0, no fonts, no file or network access), into a PNG reference image at its own real size (20 px/mm, at most 8192 px a side and 32 MP), so the format is unchanged; File ▸ Import reference… and Insert SVG… still import an SVG as geometry. Nesting and `<use>` expansion are bounded; images it points at aren't loaded and its text isn't drawn, and both say so. **Sharp when zoomed in (M6, #682, format v45)**: the picture also keeps its SVG (`RefImage.svg`, plain text, at most 8 MB; a larger one keeps the PNG only and says so), and the canvas re-draws the visible part at the zoom on screen once the view has been still for 0.15 s, in √2 zoom steps, at most 16 MP on the desktop (a worker thread) and 2 MP on the web (the UI thread); the PNG is drawn until then. At most two re-draws are kept per picture and 64 MP in all. A `.locus` file's SVG is checked again on opening with the same rules; one that fails is dropped, the picture keeps its PNG and the user is told, and the file still opens. A turned picture draws its PNG.
  - Inserting a Locus drawing (M7, #942): INSERT ▸ Insert Locus drawing… adds another `.lcs` or `.locus` drawing to the open one as a single `InsertDrawing` command; the other file is only read. It lands in the middle of the view, selected, with Move open; the view only zooms out, about its middle, when the drawing is bigger than it. Into an empty drawing, a Locus drawing, SVG, DXF or picture lands with the middle of what came in exactly on 0,0 and the view is fitted beside the Move panel; "Original position" then puts a Locus drawing, SVG or DXF at its file's coordinates (#1004). A copy that would lie on shapes like its own steps right and down until it can be seen apart from them. "Original position" puts it at its own coordinates instead, even exactly on top (the status line says so), and zooms and pans as needed to show the whole drawing clear of the Move panel. OK, Enter, clicking away or anything else keeps it; Esc, Cancel or Undo takes the whole insert back. The command carries the offset (none when absent), everything that comes in moves by it before the constraints apply, and the insert with its placement is one undo step. Shapes stay editable. Its layers go above the open drawing's and are never merged into them (empty ones are left out; a taken name gets " 2", " 3"…). A parameter of the same name and value is shared, a different one renamed `name_2`; an identical brush is shared; pictures keep their bytes. The machine, bed placement, view, units and drawing-wide switches stay the open drawing's, and one status line says what was changed. A drawing that is damaged, newer, empty or would take the result past what Open accepts is refused whole. MCP and plugins cannot send the command.
  - Calibrate (M5, #391): as Fusion's, pick two points on a reference (snapping to its points, or anywhere on an image) and type the real distance; the whole reference (points, radii and image) scales as one `ScaleReference` command. The scale is stored in the reference, and the layer stays locked. **Pivot (#464, #468):** by default a reference scales about its **centre** (the middle of its image and geometry), so one centred on 0,0 stays centred. "Scale about" in the Calibrate dialog also offers **Anchor corner** (an image's placement origin or the bottom-left of a vector reference's geometry, so one placed at 0,0 stays at 0,0) and **First point**. The hint under the choice says which point stays put, and the choice is remembered. Typing an image's width in the Inspector uses the same choice (Centre or Anchor corner). Each scale is one undoable command.
  - Placing references (M6, #463): the shapes' **Move / Rotate / Scale** tools and manipulator (§6.2, #219) also place a whole reference. Select it by clicking its image or geometry, or its Browser row, then pick the tool from the ribbon or the Inspector's Place buttons. Values can be typed while dragging, as for shapes. Each commit is one `TransformReference` command, which moves its points, radii and image together, including a turned image (format v22). The Reference layer stays locked; only these tools and Calibrate move it. Scaling is **uniform by default**, as for shapes. **Alt+drag** on the scale handle, or turning **Uniform** off in the Scale dialog or the Inspector (separate X and Y factors, or Width and Height), scales X and Y freely (owner decision 2026-11-24). A free scale goes along the reference's own axes: an image's edges, even when turned, or the page axes for a vector reference. Images store separate pixel width and height (format v23). A vector reference's circles and arcs become cubic Béziers within `EXPORT_TOL`, which the scale maps exactly; a constraint on one of them refuses the free scale with the reason. The Inspector also shows a reference image's centre X / Y and angle, and typing one commits the same command.
- Packaging/installers: Windows Inno Setup installer + portable zip, macOS `.dmg`, Linux AppImage, Flatpak and `.deb`.
- **Touch/pen input** epic (tablet and stylus interaction on the canvas).

**M5 — Fusion-style UX** (owner feedback after M3/M4; closed 2026-11-23, acceptance #295)
- Fusion-style sketch UI to the owner-approved mockup and [ADR 0017](adr/0017-fusion-style-ui.md) ([`docs/ux/m5-design.md`](ux/m5-design.md)): ribbon (Create / Modify / Constrain / Inspect / Insert / Select), browser tree, sketch palette, context Inspector, marking menu, Fusion's keys, versioned dock layout with panes and dialogs as real OS windows. Built on an action registry and a tool trait.
- Fusion-style tools: pick → drag a handle or type → Enter/Esc, with editable dimensions. Move / Rotate / Scale, offset, fillet and chamfer handles, linear and circular patterns with handles and a picked direction, mirror, Bézier trim/extend/break, chain select, Delete key.
- Style per object (stroke, width, pen, opacity), and fills per region (§0). Per-layer regions, engrave modes, per-layer and PNG export.
- Machine profile per document: it drives the bed, the layer operations and the dockable Machine preview with job placement (§0).
- Text: re-editable, font picker, alignment, letter spacing, text on a path. Raster references (PNG/JPEG) and Calibrate (§13 M4 notes).

**M6 — Line, brush and fill styles** (epic #424; starts 2026-11-24)
- Design pass first (#425): a mockup the owner signs off, `docs/ux/m6-design.md` and an ADR for the style model, the core stroke-expansion engine (variable-width offset, dash splitting, path-mapped art, scatter and pattern placement; wasm32-clean, bounded counts as §6.2.1, never panics) and the UI.
- **Line styles:** width profiles and taper (#426), dashes and gaps (#427), caps and joins (#428), multi-strokes (#429).
- **Brushes:** calligraphic (#430), art (#431), scatter (#432), pattern (#433), vector paint and contour (#434), and a brush library and Brushes panel (#435). New from selection keeps line widths to scale; it notes when the lines are wide for the artwork (at least a tenth of its size), and **Ignore line widths** draws every line thin (2 % of the artwork's size), stored in the artwork itself, so the brush has no setting of its own and the format is unchanged (#665). A scatter brush's copies can each take a colour of their own, at random or from a list, with a Max colours cap (#622, §0). New from selection also takes **text** (#613): an outline font's letters are filled in the text's colour, counters left open, and a single-line font's strokes are lines of the text's width. A brush's picture shows its artwork's own colours. Drawn **translucent**, a brush's artwork is painted as it is opaque: each filled shape is cut by the shapes painted after it, so within one copy of the artwork every point is painted once, on the canvas and in SVG, PDF and PNG alike. Separate copies (scatter copies, pattern tiles) still show through one another, a line shape is not cut (it does cut the fills beneath it), and an artwork whose cut would pass 2 000 pieces is drawn uncut. A brush **dragged from the Brushes pane onto a path** draws that path's whole chain (one undo step), the path showing as hovered while the pointer is over it; clicking still draws the selection (#613). An art brush's **kept start and end** are also two handles on its artwork in the brush's fields, beside the number fields; a handle commits when let go, and the two never cross (#613).
- **Fills:** gradient fills (#436).
- **Machine output for every style:** Draw/plot emits the styled geometry, Cut/Score/Engrave use the real path or the expanded outline, SVG/PDF/PNG stay visual where the format allows, DXF/HPGL get expanded geometry, and an **Expand to geometry** command turns any style into editable curves. Styles are stored in `.locus` with a format bump and migration test, and every change goes through the command API (§11).
- Also in M6: edit timeline and history panel (#446), layer blending modes and an opt-in for cross-layer regions (#459), auto trace of raster references (#461), drag-reorder layers (#462), on-canvas move/rotate/scale handles for references (#463), larger Bézier handles (#470), and fonts listed from the OS so Adobe Creative Cloud fonts appear (#477).
- Last of all: the egui 0.37 upgrade (#397).

**Later (after M4)**
- MCP for the web build, if a safe transport exists.

---

## 14. Testing strategy

- **Golden-file tests**: `.locus` fixture → export → compare against committed SVG/DXF output (normalised).
- **Solver property tests** (`proptest`): random valid constraint sets converge; adding then removing a constraint returns to same DOF.
- **Round-trip tests**: save → load → save is byte-identical.
- **Migration tests** for every format version.
- **Validation tests**: fixtures with open paths, duplicates, self-intersections.
- Manual acceptance: import exports into LightBurn, Cricut Design Space, and a DXF viewer each milestone.

---

## 15. Plugin system

### 15.1 Approach
- Plugins are **WebAssembly components** run by `wasmtime`, with the interface defined in **WIT** (Component Model).
- Why: sandboxed by default, one binary runs on all three OSes, plugin authors can use any language that targets WASM components (Rust first-class via the SDK; others best-effort).
- Rejected: native dynamic libraries (`.so/.dll/.dylib`) — no sandbox, unstable Rust ABI, per-platform builds. Lua/Rhai scripting — possible later as a convenience layer for simple generators, but not the primary API.

### 15.2 Plugin kinds (v1 → v2)
| Kind | What it does | Milestone |
|---|---|---|
| **Generator** | Takes parameters → returns geometry (+ optional constraints). E.g. finger-joint box, living hinge, gear, Voronoi pattern. | M3 |
| **Modifier** | Non-destructive transform of selected regions/paths. E.g. tabs/bridges for cutting, dogbone corners, dashed score lines. | M3 |
| **Exporter** | Validated export geometry + layer ops → bytes. E.g. HPGL, G-code, machine-specific SVG dialects. | M3 |
| **Importer** | Bytes → reference geometry on a locked layer. | M4 |
| **Validator** | Extra pre-export checks (e.g. minimum feature size for a given material). | M4 |

Out of scope for v1: plugins adding arbitrary UI, new sketch tools with custom interaction, or new constraint types (solver stays core-only).

### 15.3 Interface principles
- Plugins **never touch the document directly**. Host passes immutable snapshots in, plugin returns data out; host turns the result into an undoable command.
- Generators/modifiers declare a **parameter schema** (number with unit + range, integer, bool, enum, string, document-parameter reference). Host renders the panel — no plugin UI code.
- Generator output geometry can be anchored by constraints like any other entity (the generated group gets a constrainable origin/frame).
- Interface is **versioned** (`locus:plugin@1.0.0`). Host supports current major + previous major. Breaking changes only on major bumps.

### 15.4 Security model (capability-based, deny by default)
- No filesystem, network, clock, env or random access unless declared in the manifest **and** granted by the user at install time.
- v1 grantable capabilities: none needed for generators/modifiers; exporters/importers receive bytes from/to the host — the **host** does the file dialog and I/O, so plugins still get no filesystem access.
- Resource limits per call: fuel/epoch-based CPU limit, memory cap (default 256 MB), timeout (default 5 s for generators; configurable). Exceeding a limit aborts the call cleanly with an error, never crashes the app.
- Plugin crashes/traps are contained and reported; document state is unchanged.
- Manifest (`plugin.toml`): id (reverse-DNS), name, version, author, licence, kinds provided, API version, requested capabilities, optional SHA-256 / signature.
- Optional signing later (minisign/sigstore); unsigned plugins allowed but labelled.

### 15.5 Documents and plugins
- Document stores, for each plugin-generated object: `plugin_id`, `plugin_version`, parameters, **and the cached output geometry**.
- A document must **open and export correctly without the plugin installed** (uses cached geometry; object becomes non-editable with a clear "plugin missing" badge).
- Re-generation only occurs when parameters change or the user explicitly updates the plugin version. Plugin output must be deterministic for identical inputs (no RNG without a seed parameter).

### 15.6 Licensing
- The core is AGPL-3.0. Whether a WASM component talking over a defined interface is a derivative work is legally unclear.
- **Decision required:** add an explicit **plugin exception** (in the style of the GCC Runtime / Classpath exceptions) stating that plugins communicating solely through the published `locus-plugin-api` WIT interface may use any licence. This keeps the ecosystem open to permissive and proprietary plugins while the core stays AGPL.
- `locus-plugin-api` (WIT + guest SDK) itself is licensed **MIT/Apache-2.0** so plugin authors don't inherit AGPL obligations by depending on the SDK.
- Draft wording: [ADR-0006](adr/0006-plugin-licence-exception.md). Not legal advice — have the exception wording reviewed before the first public release (#83).

### 15.7 Distribution
- v1: install from a local `.locusplugin` archive (manifest + `.wasm` + optional icon/readme).
- Later: optional index/registry (Git-based list is sufficient initially). No auto-update without user consent.

### 15.8 Testing
- Host test suite with fixture plugins: well-behaved, panicking, infinite-loop, memory-hog, wrong-API-version, malformed output.
- Golden tests for first-party plugins.
- `locus-cli` can run a generator headlessly: `locus-cli plugin run <plugin> --params params.ron --out out.svg`.

---

## 16. MCP server (AI client integration)

### 16.1 Purpose
Let users connect **their own AI client of choice** (Claude Desktop, Claude Code, other MCP-capable clients, local LLM front-ends) to drive the app: create and constrain geometry, apply generator plugins, inspect DOF/validation, and export. The app ships **no AI model and no cloud dependency**.

### 16.2 Implementation
- Crate `locus-mcp`, using the official Rust MCP SDK (`rmcp`) 3.8, targeting MCP revision 2026-07-28 (2025-11-25 clients also accepted) — [ADR-0005](adr/0005-mcp-sdk.md).
- Thin adapter over the §11 command API; no business logic in `locus-mcp`.
- Transports:
  - **stdio** — `locus-cli mcp --doc file.locus` runs headless against a file (no GUI needed; good for scripting and CI).
  - **Streamable HTTP, localhost only** — attaches to the running GUI so the user watches edits live.
- Reference: SolidCraft ships a built-in MCP server — review its tool design.

### 16.3 Tools (initial set)
| Tool | Scope |
|---|---|
| `get_document_summary` (layers, params, entity/constraint counts, DOF, solve status) | read |
| `list_entities` / `get_entity` (filter by layer, type, region) | read |
| `list_constraints`, `get_dof_report`, `get_conflicts` | read |
| `render_preview` → PNG of current view or a region (so the AI can *see* the result) | read |
| `validate_export` → validation report from §8 | read |
| `list_plugins` + parameter schemas | read |
| `add_entities`, `modify_entity`, `delete_entities` | write |
| `add_constraints`, `remove_constraints`, `set_dimension` | write |
| `set_parameter` (document parameters/expressions) | write |
| `create_layer`, `set_layer_props`, `move_to_layer` (subject to §4 layer rules) | write |
| `run_generator` / `apply_modifier` (installed plugins) | write |
| `export` (format + operation profile) → returns bytes or writes via host-confirmed path | export |

Resources: current document (RON snapshot), layer list, plugin catalogue. Errors returned as structured data (e.g. over-constrained set with entity IDs) so the AI can self-correct.

### 16.4 Security & privacy (non-negotiable)
- **Off by default.** User enables it explicitly per app install; status indicator always visible while active.
- HTTP transport binds **127.0.0.1**, never 0.0.0.0. The one exception is the opt-in network-clients setting below (#272). Requires a per-session bearer token shown in the UI (copy to client config). Validate `Origin` header to block DNS-rebinding from browsers.
- The `Host` header must be `127.0.0.1` or `localhost`. An opt-in setting, **Allow Docker clients** (off by default), also accepts `host.docker.internal`, so MCP clients in Docker Desktop containers on the same PC (e.g. Open WebUI) can connect; Docker forwards that name to the host's loopback, so the bind is unchanged. The token, `Origin` refusal, scopes, approvals and caps apply as before, and the enable dialog says that programs in containers can then try to connect (#270).
- **Network clients (opt-in, off by default; owner decision 2026-11-12, #272).** A deliberate exception to loopback-only, for AI clients on other machines on the owner's LAN. When on, the server *also* binds one private IPv4 address the user picks (RFC 1918 or link-local); `0.0.0.0` and public addresses are refused. Connections are accepted only from a client allowlist of private IPs or CIDR ranges, empty by default, checked before any HTTP or MCP handling. The bound address is accepted as `Host`. The token, `Origin` refusal, scopes, approvals and caps are unchanged; the token can optionally be kept across restarts, with a regenerate button. The traffic is **plain HTTP**: the enable dialog says it can be sniffed (drawing and token) and recommends an SSH tunnel or a VPN such as Tailscale to the loopback server instead. TLS is a possible follow-up.
- **Scopes:** read / write / export granted separately. Default grant = read only.
- **Approval modes:** "ask for each write", "ask per session", "allow" — user-selected; export always asks unless explicitly allowed.
- AI edits are grouped into **labelled undo transactions** ("AI: added 12 entities, 9 constraints") — one undo reverts an AI action.
- No filesystem access beyond host-mediated export/import with user confirmation; no arbitrary path writes.
- No telemetry; the app never sends document content anywhere. Whatever the user's AI client does with returned data is outside the app — state this in the enable dialog.
- **Crash log (desktop, #724).** The Windows exe has no console, so a panic writes a small `crash.log` in the data folder (so `LOCUS_DATA_DIR` moves it): app version, the panic's source location in Locus's own code, the message only when it is a static string, and backtrace function names. Never a formatted message, document content, file names or paths. It keeps the last five crashes under 16 KB, is written locally, never sent anywhere, and writing it never panics.
- **Crash report (desktop, #927).** At the first start after a crash, the window that offers the recovery copy also offers a report: the version, system, graphics adapter, the crash log entry and what the user types, never the drawing, its name or a path. The window shows the whole text. Locus sends nothing itself: "Report on GitHub" opens the browser at a filled-in issue (address at most 6 000 bytes, backtrace shortened first) for the user to submit, and "Copy report" copies it. Each crash is offered once; Help, Report a problem opens it by hand. **The window and the way back (#946):** one framed row per kept drawing, Discard and Open, with the report folded beneath; **Not now** and Esc leave the copies on disk, and **File ▸ Unsaved work (n)…** (also in the command search), shown only while there are some, opens the window again without the crash report. The folder is read when that menu or window opens; copies held by a running Locus are never listed. A panic off the main thread, which leaves Locus running, is worded "ran into a problem".
- Rate limiting and payload size caps on write tools.
- Plugins **cannot** call MCP or see MCP sessions.

### 16.5 Testing
- Integration tests driving `locus-cli mcp` over stdio with scripted tool calls → golden documents.
- Security tests: non-loopback bind rejected, missing/invalid token rejected, bad `Origin` rejected, scope enforcement, approval-mode enforcement.

---

## 17. Instructions for Claude Code

- Start with **M0 only**. Do not build features beyond the milestone.
- Produce ADRs in `docs/adr/` for every §12 decision, with measured spike results, before committing to a choice.
- Keep core crates free of GUI dependencies and WASM-compatible.
- Run `cargo-deny` and reject any dependency violating §2.
- Flag (don't silently resolve) any conflict between this spec and what the spikes reveal.
- The full working agreement — environment, branching, code style, testing, Definition of Done, off-limits list — lives in [`CLAUDE.md`](../CLAUDE.md). Where the two disagree, flag it.

---

## 18. Reference applications

Study these for UX, constraint behaviour and output conventions. **Do not copy code** from anything incompatible with AGPL-3.0; for permissive projects, retain notices.

| Project | Licence | Why it matters |
|---|---|---|
| **SolidCraft** — github.com/tangency-labs/solidcraft (formerly bherbruck/solidcraft) | MIT OR Apache-2.0 | Pure-Rust clean-room Fusion 360 reimplementation, with a built-in MCP server (reference for §16). Closest match to the target sketch UX (Fusion-style sketch tools, constraints, expressions in dimension fields, first-dimension-scales-sketch behaviour, sketch text). Also a candidate source for the solver (§3) and a reference for Rust CAD app structure. Desktop + browser build. |
| **Autodesk Fusion 360** (sketch environment) | Proprietary | The UX benchmark: auto-constraints while drawing, fully-constrained colour state, profile detection, construction geometry. Behaviour reference only. |
| **SolveSpace** | GPLv3+ | Mature constraint solver (libslvs), DOF feedback, SVG/DXF export. |
| **FreeCAD Sketcher** | LGPL-2.1+ | PlaneGCS solver; conflict/redundancy reporting UX. |
| **Dune 3D** | GPLv3 | Modern SolveSpace-derived UI; good reference for constraint UI polish. |
| **CAD Sketcher (Blender add-on)** | GPLv3 | Constraint sketching bolted onto a non-CAD tool — useful for hybrid freeform/constrained thinking. |
| **Cuttle** | Proprietary | Closest competitor in the cut-design space: parameters, live modifiers, scripted plugins — but **no geometric constraints**. Reference for modifier/plugin UX and cut-oriented workflow. |
| **LightBurn** | Proprietary | Industry-standard layer→operation mapping for lasers; target import compatibility. |
| **Cricut Design Space** | Proprietary | Target SVG import compatibility for vinyl/craft cutters. |
| **Vectorworks** (2D constraints) | Proprietary | Example of geometric + dimensional constraints on general 2D objects. |
| **LibreCAD / QCAD** | GPLv2 / GPLv3 | 2D CAD and DXF conventions. Note LibreCAD is GPLv2 — reference only, no code. |
