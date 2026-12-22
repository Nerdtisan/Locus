# ADR-0020: Portable user library: one `.locuslib` file

- **Status:** Accepted. The owner answered the four questions as recommended on 2026-12-02 (#571); all four steps are built (#571).
- **Date:** 2026-12-01
- **Spec:** `docs/SPEC.md §10` (files, atomic saves), `§7` (machine profiles), `§11`, `§16.4` (MCP secrets); ADR 0019 decision 1 (brush library)
- **Issue:** Nerdtisan/Locus#571; related #435, #436, #561, #565, #286, #598

## Context

What a user makes outside a document lives in the app's own settings on one computer, in eframe's storage:

| Made by the user | Where it is now | File for it now |
|---|---|---|
| Gradient presets (#436, #580, #598) | `locus.settings.v1` → `gradient_presets` | none |
| Brushes (#435) | `locus.settings.v1` → `brushes` | `.locusbrush` |
| Machine profiles (#236, #286) | `locus.settings.v1` → `profiles` | JSON, one at a time |
| Toolbar pins (#299) | `locus.toolbar.v1` | none |

Dash patterns, width profiles and keyboard shortcuts have only built-in presets today: there is nothing of the user's to carry yet. The format must take them when they come.

The owner wants all of it portable: export, import, back up, and a plain file that can sit in a cloud or network folder. Library files are untrusted input, and secrets must never be in one.

## Options

### Where the library lives

- **A. Stay in the settings; export and import only.** Least work. But there is no plain file to copy, a cloud folder can't hold it, and losing the settings loses everything. Doesn't meet the request.
- **B. One live file, `library.locuslib`.** The app reads and writes it directly; export and import use the same format. One thing to copy, back up or share.
- **C. One file per item in a folder.** Cloud tools merge it best, but a user can't send one thing, names clash with file-name rules, and half-synced folders are a state of their own.

### The format

- **RON**, as `.locus`. Readable, but unknown parts can't be kept: RON has no generic round trip that is safe across versions.
- **JSON**, as `.locusbrush` and the settings. Unknown kinds can be kept as they are.
- **Zip** of JSON files. Only worth it with binary content (fonts, images). None is planned.

## Decision

**Option B, in JSON.**

### 1. The file

```json
{
  "locuslib": 1,
  "kinds": {
    "gradients": [ { "uid": 41207, "name": "Sunset 2", "with_type": true, "gradient": { … } } ],
    "dashes":    [ { "uid": 90311, "name": "Stitch", "dash": { "pattern": [3, 1] } } ],
    "strokes":   [ { "uid": 55102, "name": "Rails", "strokes": [ { "offset": 1.5, "width": 0.3 } ] } ],
    "brushes":   [ … as in .locusbrush … ],
    "machines":  [ … machine profiles … ],
    "toolbar":   [ { "group": "create", "pins": ["sketch.line", …] } ]
  }
}
```

- Every kind is a list. Every item has a `uid`, a `u64` made when the item is made, so a rename isn't a new item. Brushes have one already; a machine profile's is its `id`, which documents refer to.
- A **new kind** is a new list: no version change. A reader keeps a kind it doesn't know exactly as it was, so an older Locus sharing the file never loses a newer one's work. `locuslib` goes up only when an existing list changes meaning, and a file with a higher number is refused with the reason.
- Order is the user's, and writing is stable (§10): the same library gives the same bytes.
- **A single kind** exports as the same file with one list. `.locusbrush` is still read and written.
- The code is `locus-export::library`, next to `brushes`: no I/O, wasm32-clean, no new dependency (`serde_json` is there).

### 2. What is in it, and what never is

**In:** gradient presets, brushes, machine profiles, toolbar pins, since #721 dash presets and extra-stroke presets (`dashes`, `strokes`; an extra-stroke preset keeps the millimetres it was saved with), and since M7 colour schemes (#623, kind `schemes`, no version change). Later, with their features: width presets, shortcuts, swatches (#561).

**Machine profiles** hold only what a machine is (format, units, bed, colours, offsets), no port, path or token; a test lists their fields, so adding one means checking this again.

**Never:** the MCP token, scopes and approvals (`locus.mcp`), plugin grants, recent files, window and dock layout, autosaves, or any document. The library type has **no field that could hold them**: it is built from the four lists above, never by copying the settings and removing things. A test fills every settings key with a marker and checks that none but the four kinds' appears in an export.

**Can't be made portable, and why:** installed **plugins** (code, installed and approved per computer; a pin to one is kept and shows once it is installed), **fonts** (licences; documents keep text's geometry anyway, §9), and **window layout** (it fits one set of screens).

### 3. Safety

Untrusted: size checked before parsing (32 MB), counts before use (256 brushes, 64 machines, 256 gradients, 256 dash presets, 256 extra-stroke presets, 64 toolbar groups), names bounded and without control characters, every item through its own `validate`. A bad item is **skipped and counted** ("2 brushes were not valid"); it never fails the rest. No panic on any input (fuzzed by proptest). Nothing from the file is logged.

### 4. Where the file is

- **Desktop:** `library.locuslib` in Locus's data folder. Preferences ▸ Library shows the path, with **Show in folder** and **Change folder…** (a cloud or network folder). Choosing an empty folder puts a copy of the library there without another question; Locus's own copy stays in its data folder, and Preferences and a message say where the library now is. If the folder already has a library, Locus asks.
- The chosen folder is this computer's setting; it isn't in the library.
- **Web:** in the browser's storage, with Export (download) and Import (upload). No folder.
- Saves are atomic (temp file and rename). The last 5 versions are kept beside it as `library.backup-1.locuslib` …; a backup is made before every import and every migration.
- A missing folder (a cloud drive that isn't mounted) **never** starts an empty library over the user's: Locus uses the last copy it read, kept in its own data folder, says so, and writes to the chosen folder when it is back.
- As built (step 3): Locus always works from the copy in its data folder and keeps the chosen folder's file in step, on a background thread, so a drive that doesn't answer never stops it. What the two last agreed on is kept beside the copy (`library.synced-….locuslib`) as the merge base of §5, so a deletion made while the folder was away stays deleted. A folder without the file, or with one that isn't a library, is never written to until the user chooses it again.
- With a library there already, Locus asks: **Combine both**, **Use the one there** or Cancel; yours is kept first as `library.before-folder.locuslib`.

### 5. Two computers, one cloud folder

Locus reads the file at start and when its window gets focus, and looks again before writing. If it changed meanwhile, the two are merged item by item by `uid` against what was last read:

| Here | There | Result |
|---|---|---|
| unchanged | changed, added or deleted | theirs |
| changed, added or deleted | unchanged | ours |
| changed | changed | both kept, ours renamed "… (this computer)" |
| deleted | changed | theirs kept |

A stroke preset may be set to scale with the line's width (#721); it then also keeps the width of the line it was saved from. An older Locus reads it as a millimetre preset.

A kind's order is part of it (#721). If only one computer touched the list, its order is kept whole. If both did, the order is the file's, then what only this computer has: a reorder made here at the same time is lost, but no item is. That is accepted rather than adding ordering logic.

No clock is compared. Cloud tools' own conflict copies are separate files, and can be imported.

### 6. Import

1. Pick a `.locuslib` or `.locusbrush` file.
2. A list, by kind, each item with its picture (swatch or stroke), ticked: what's inside, and what clashes. Same `uid` and content: already there, not listed for import.
3. A clash (same `uid` with other content, or same name) asks: **Keep both**, **Replace** or **Skip**, per item and for all. Keep both is the default. Nothing is replaced silently.
4. **Undo import** stays in Preferences ▸ Library until the next change; it restores the backup. It is outside the document's undo, as the library isn't the document.

Replacing a machine profile keeps its `id`, so documents that use it follow; keeping both gives the new one another `id`. A profile with a built-in preset's `id` is left out, as it would hide the preset. A toolbar group can't be kept twice: it asks **Replace** or **Skip**, and Skip is the default.

### 7. Moving today's settings

At the first start with this version: backup of the settings value, the four kinds copied into a new library, the library **read back and compared item by item**, and only then used. The old keys stay untouched for two releases, so going back to an older Locus still finds them. Tested with real settings from every version that has had these keys.

As built, in two moves (gradients and brushes first, machine profiles and toolbar pins later): each version takes only the kinds not moved yet on that computer from the settings, so something deleted from the library since the first move doesn't come back.

### 8. Order of work

1. `locus-export::library` (format, validation, merge) and its tests.
2. The live file, migration, backups; gradients and brushes read from it.
3. Preferences ▸ Library: export, import with clashes, undo, folder.
4. Machines and toolbar pins.

Each is its own PR.

## Measurements

None needed for the choice: no performance question is open. At 256 brushes of 2 000 pieces (the limits) a library is tens of MB; step 1 records read and write times at the limits, and the 32 MB cap is revisited if they need it.

Step 1 (`library_at_the_limits`, release build, the dev container on the host above): 256 gradients, 256 copies of the largest bundled brush and 64 machine profiles make a 1.2 MB file, written in 15 ms and read in 4 ms. Brushes drawn by users can be far larger; the 32 MB cap stays, and a file over it is refused with the reason.

## Questions for the owner (answered 2026-12-02: all as proposed)

1. **Folder:** default to Locus's data folder (proposed: always local, never half-synced), or to `Documents\Locus`, where it is easier to find but OneDrive may sync it without being asked?
2. **Both computers changed the same item:** keep both (proposed), or ask?
3. **Units, theme and display toggles:** leave them out (proposed: they're each computer's), or offer them as a fifth kind, unticked?
4. **Toolbar pins:** in "Export everything" by default (proposed), or only when ticked?

## Consequences

- The settings stop being the place for anything the user makes; new features add a list to the library.
- A shared file brings merge code that has to be right. It is pure, small and property-tested (merging is the same whichever computer writes last; nothing unchanged is lost).
- Older Locus versions don't read `.locuslib`; they keep their own frozen copy in the settings.
- Revisit if the library ever holds binary content (then a zip container), or if item-level sharing needs more than files.
