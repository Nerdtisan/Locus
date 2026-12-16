# ADR-0023: Ellipses as constrained Béziers, ovoids as tangent arcs

- **Status:** Accepted
- **Date:** 2026-12-16
- **Spec:** `docs/SPEC.md` §4 (entities), §5 (constraints)
- **Issue:** Nerdtisan/Locus#648

## Context

M7 adds Ellipse and Ovoid tools. Locus has points, lines, circles, arcs and cubic Béziers; §4 lists an ellipse entity as v2. The shapes must stay editable by dragging and by dimensions, bound regions, and export to SVG, PDF and DXF. #648 asks for the storage to be decided in an ADR.

## Options

### Option A — a true ellipse entity

Exact, five parameters, and a DXF `ELLIPSE` on export. It needs solver residuals for points on and curves tangent to an ellipse, elliptical arcs for trim and break, an exact arrangement for regions and booleans (ADR 0008), offsets, strokes and dashes, hit-testing and snapping, every exporter, and a new geometry kind in the plugin API and MCP. That is a milestone of its own.

### Option B — four cubic Béziers held by constraints

A centre, four axis ends and two construction axes: the centre is the midpoint of both and they are perpendicular. Each of the eight handles is held at `k = 0.551915` times the other half-axis from its end, by one new constraint:

`ScaledOffset { point, from, a, b, factor }`: `point − from = factor · (b − a)`.

The relation is affine, so the four curves are always the same affine image of the circle approximation. Everything that already works for Béziers works for the ellipse. Costs: it is an approximation, it is four curves, and it needs a format bump for the constraint.

No existing constraint can stand in: Midpoint gives a share of one half, and nothing else relates two lengths by a constant.

### Option C — four tangent arcs for the ellipse

No new constraint, but it is not an ellipse: curvature jumps at the joins and the outline is visibly off at most axis ratios. It is, however, exactly what an **ovoid** is in drafting practice.

## Measurements

Largest distance from the four Béziers to the true ellipse with the same axes, for an ellipse **1000 mm long** (400 samples per curve, nearest point by Newton). Reproduce with `cargo test -p locus-doc stays_within`; the test fails above 0.1 mm.

| Width (mm) | Ratio | Worst deviation (mm) |
|---:|---:|---:|
| 1000 (circle) | 1 : 1 | **0.098** |
| 800 | 1 : 0.8 | 0.096 |
| 500 | 1 : 0.5 | 0.088 |
| 200 | 1 : 0.2 | 0.060 |
| 50 | 1 : 0.05 | 0.020 |

The worst case is the circle: 0.0196 % of the radius, under 0.1 mm on a 1000 mm ellipse. It scales with size, so a 100 mm ellipse is within 0.01 mm.

An ellipse solves to 5 degrees of freedom with no redundant constraints.

## Decision

Option B for the ellipse and Option C's four tangent arcs for the ovoid. No new entity kind. **A true ellipse entity (Option A) is rejected for now**: its cost is out of proportion to an error under 0.02 %.

## Consequences

- New constraint `ScaledOffset`, format **v49**. `factor` must be finite and at most 1000 either way. It has no canvas symbol: eight badges per ellipse would say nothing useful.
- The ovoid needs no format change.
- DXF and plugins receive an ellipse as the Béziers it is. Trimming a quarter breaks the ellipse up, as with a polygon.
- Revisit if elliptical arcs are wanted as sketch geometry, or if users need DXF `ELLIPSE` output. Existing ellipses could be converted: the axes and centre are all there.
