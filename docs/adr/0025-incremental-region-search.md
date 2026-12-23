# ADR-0025: Search for areas again only around an edit

- **Status:** Proposed (the owner approved both stages on #811 on 2026-12-23; this ADR is the design they build to)
- **Date:** 2026-12-23
- **Spec:** `docs/SPEC.md §6.3`, `§12.20`
- **Issue:** Nerdtisan/Locus#811

## Context

After every edit, each layer whose curves changed is searched for closed areas from scratch (`locus_region::detect`). On a trace of 219,473 curves that is about 0.55 s on Linux and 0.85 s on Windows, felt after placing, letting go of, undoing and redoing a shape on the trace's layer. Unchanged layers already keep their areas (#512).

The result must be identical to a full search: the same areas, holes, keys and order, so fills and booleans stay attached. Core crates keep free of threads and clocks, build for `wasm32`, and gain no dependency and no `unsafe`.

## Options

### Option A: keep the full search
Nothing to get wrong; the pause stays. A faster full search was done in #814 and nothing plainly wasteful is left.

### Option B: run the full search off the UI thread
Desktop only (the web build has no threads), and areas, fills and snapping lag behind the drawing. Not measured.

### Option C: search again only the groups an edit reaches (chosen)
The curves of a layer fall into **groups** that cannot affect each other. An edit searches only the groups it reaches and keeps the areas of the rest.

### Option D: hooks in each command saying what changed
Rejected. Undo, redo, the solver and recipes all move geometry. Comparing the layer's curves with the ones the areas came from catches every change with one code path.

## Design

### Groups

Two curves are in one group when pieces of them come within `REACH = 4 × SNAP` (`SNAP` = 1e-6 mm) of each other, directly or through other curves, or when they belong to the same entity. The arrangement's sweep already visits these pairs, so the grouping is a union-find inside it.

Curves in different groups are more than `REACH` apart. They share no vertex, so splitting, snapping, coincident-edge removal, pruning and face tracing never cross a group.

### What is searched again

The cache keeps each layer's curves, in entity order, as it does today. After an edit the new list is compared with it, entity by entity:

- **Changed entities:** added, removed, or with any different curve.
- **Groups searched:** every group that held a changed entity, plus every group that new geometry comes within `REACH` of.
- Their remaining curves and the new ones are arranged and grouped again, so groups join and split by themselves.

| Edit | Changed entities | Result |
|---|---|---|
| Add | the new curves | their groups and any they touch, possibly joined into one |
| Move, reshape | the old and new shapes | the groups left and the groups arrived at |
| Delete | the removed curves | their groups, possibly split into several |
| Undo, redo, solve, recipe | whatever differs | the same rules; no snapshots are kept |

### Keys and order

**Keys and order depend on input order today**, in five places. This is the main risk:

1. the index among areas with the same outline entities is by centroid x then y, and equal centroids keep the order they were found in;
2. of two coincident pieces, the first one's entity names the edge, and so the key;
3. the first point of a snapped cluster gives the vertex its position;
4. holes are listed in the order their outlines were traced;
5. a run of pieces up to `SNAP` long is joined in input order, across entities.

Input order is entity order, and a group's pieces keep their relative order when searched alone, so 1 to 4 come out the same. Every area with a given set of outline entities lies in one group, so **the indices of untouched groups never change**. For 5, the existing linear pass over short pieces runs on the whole layer (15 ms at 219,473 curves), and the layer is searched in full if a changed entity or its neighbour in input order has such a piece.

New areas are merged into the kept list by key; nothing else is re-sorted.

### Holes

An outline that is the outside of a component is a hole of the smallest area of another component around it. After an edit this is worked out again only for outsides that could have a new host: those in the removed areas' holes, and those (hosted or not) inside the box of an added area. Hosted outsides are read back from the kept areas' holes; only the unhosted ones are stored. Holes never change a key.

### When the whole layer is searched

- there are no kept areas for the layer: document opened, layer shown again, layer newly given curves;
- the curves to search are more than half the layer's;
- the short-piece case above;
- in stage 1 only: any curve was removed or changed.

Layers with cutters keep their own areas this way; the pieces the cutters divide them into are still searched in full. Text areas and booleans are built from the areas afterwards and need no change. Each of many layers is compared and searched on its own.

**A layer where everything touches is one group, and gains nothing.** That is true of a grid, many CAD drawings, or a trace with a connected background. A line drawn across a whole trace joins the groups it crosses, and later edits on any of them search the joined group.

### What is kept, and when it is dropped

Already kept today, at 219,473 curves: the curves (about 14 MB) and the areas (438,186 edges at 56 bytes, about 25 MB). Added: a group number per curve (0.9 MB), a box per group (under 0.2 MB), and the unhosted outlines. **Estimated 2 to 5 MB more at this size, under 15 MB at 696,132 curves**; to be measured in stage 1.

It is dropped with the layer's areas: when the layer has no visible curves, or another document is loaded. Undo keeps no extra copies.

## Measurements

A throwaway test-only prototype on dev `c39dc94`: Linux release, one 4-core container. Input: the region curves of an Auto trace of the generated picture used on #811 (219,473 curves, 3,739 areas, 3,735 groups, largest 732 pieces), and a colour trace of it (696,132 curves, 26,386 areas, 4,770 groups, largest 4,488).

**The prototype built its result by re-running the last pass (holes, keys, order) over every area, and compared it with `detect`: equal in every case below, at both sizes.** The times are for finding and searching the groups. The cheap assembly of the kept and new areas was not prototyped.

| Edit on the trace's layer (ms) | 219,473 curves | 696,132 curves |
|---|---|---|
| Full search today | 526 | 2,668 |
| Rectangle beside the trace | 1 | 2 |
| 20 mm rectangle in the middle | 3 | 10 |
| 100 mm rectangle in the middle | 5 | 17 |
| Line across the whole trace | 46 | 162 |
| Delete one traced curve | 1 | 11 |
| Move one group 7 mm (undo is the same) | 2 | 230 (26,192 pieces) |

The finding step was brute force over group boxes; that is most of the two larger figures.

The results above used grouping as a separate pass (112 ms and 774 ms). A union-find inside the arrangement's sweep was timed instead: no measurable cost at 219,473 curves (arrange 361 ms without, 351 with), 4 to 8% of arrange at 696,132. Its groups were not compared with the separate pass's.

Still paid on each edit: building the curve list from the cached Bézier arcs and comparing it. On #811 an edit on another layer, which does exactly that for the trace, took 23 ms of region search.

### What remains of the pause

Estimated for the trace's layer at 219,473 curves: **the pause falls to about that of a shape on its own layer.**

| | Today | Expected |
|---|---|---|
| Place a rectangle, frame, Linux | 690 | about 160 |
| Let go after a drag, frame, Windows | 1,080 | about 300 |
| Undo or redo of the drag, Windows | 980 | about 180 |

What is left is work on the whole drawing that this does not touch: freedom analysis (50 to 90 ms on Windows), the canvas scene rebuild (30 ms), the solve (20 ms), the curve list and comparison (about 25 ms), and layout and tessellation.

## Decision

Option C: keep the groups of each layer, compare curves to find what changed, and search only the groups reached. Stage 1 handles additions; stage 2 removals and changes, which covers move, reshape, delete, undo and redo.

## Testing

- **The full search is the oracle.** `detect` stays as it is and is what the incremental result is compared with: `==` on `Vec<Region>`, so loops, holes, keys and order, bit for bit.
- **Property tests** (`proptest`, already a dev-dependency): random layers of lines, arcs and circles, including touching, coincident, nested, near-`SNAP` and short pieces; random sequences of add, move, reshape, delete, undo and redo; compared after every step. In `locus-doc`, the same through real commands, checking that fills and booleans stay on their areas.
- **Named cases:** hole gained and lost; areas joined and split; a shape around everything; a line across everything; equal centroids; coincident edges from two entities; a cut layer; text on the layer; several layers in one command.
- **Debug builds** also run the full search on layers of up to 20,000 curves and compare. On a mismatch nothing panics: the full result is used, that layer's cache is dropped, and a counter on the `Sketcher` goes up. The app logs the count with `tracing::error!` (no geometry, ids or names); tests require zero. Release builds do not check.

## Consequences

- `locus-region` gains the grouped, repeatable search as pure code; `locus-doc`'s `RegionCache` holds its state. No new dependency, no threads, no `unsafe`, `wasm32` unaffected.
- A first search (open, show a layer) costs about what it does today.
- A new way for areas to be wrong, only after an edit, and in release builds not noticed by the program. Reopening the file rebuilds everything.
- Revisit if drawings that are one big group turn out to be common, or if the cut layers' full search is felt.
