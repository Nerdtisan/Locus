# Canvas drags and their typed routes (#642)

Every drag on the canvas should have a way to do the same thing from the keyboard, with typed values, as one undo step. This is the audit of where that stands. It is kept by hand: add a row when a new drag gesture appears, and say how to do it without the mouse.

Status: **yes** = a typed or keyboard route exists today; **gap** = none yet (tracked in #642 stage 3, slice 4).

| Drag | Code | Without the mouse | Status |
|---|---|---|---|
| Pan, zoom | `views/canvas.rs` | Canvas focused: arrows pan, + and − zoom (slice 2) | yes |
| Select (click, box) | `views/canvas.rs` | `]` / `[` walk the objects; Select all; box select is not needed once these exist | yes |
| Move the selection | `canvas/group_drag.rs` | Arrows nudge (Shift ×10); Enter opens the Move values | yes |
| Move / Rotate / Scale manipulator | `canvas/manipulator.rs` | The tool's dialog: type X, Y, angle, scale | yes |
| Move a reference image | `views/properties.rs` | Inspector Move: "drag an arrow or type X / Y" | yes |
| Fillet / chamfer size | `canvas/corner_handle.rs`, `corner_dialog.rs` | Dialog values, Enter commits | yes |
| Offset distance (new and existing) | `canvas/offset_tool.rs`, `offset_handle.rs` | The distance box: "drag the arrow or type it, one value" | yes |
| Pattern count, spacing, angle | `canvas/pattern_tool.rs` | Dialog values; handles only mirror them | yes |
| Pattern on path, mirror | `path_pattern_tool.rs`, `mirror_tool.rs` | Dialog values, Enter or OK | yes |
| Brush size | `canvas/brush_size.rs` | Inspector Size box | yes |
| Width points | `canvas/width_tool.rs`, `width_panel.rs` | Panel: type the point's width and position; arrow keys nudge | yes |
| Calibrate | `canvas/calibrate_tool.rs` | Type the real distance | yes |
| Gradient handles (start, end, centre, radius, minor axis, stops) | `canvas/gradient_handles.rs` | Inspector has Angle, Ratio and the stop list; the handle **positions** cannot be typed | **gap** (slice 4, PR D) |
| Joint (point) drag, solver aware | `views/canvas.rs` (`pick_and_select`) | Ctrl+] / Ctrl+[ select a point of the selected object; the Inspector's X and Y move it through the same solver-aware move | yes (PR 786) |
| Bézier handles, pen drag | `views/canvas.rs` (`pen_drag`) | The control points are points: Ctrl+] / Ctrl+[ reach them and the Inspector's X and Y place them | yes (PR 786) |
| Paint brush (freehand) | `canvas/paint.rs` | Freehand by nature; draw the path with the Bézier or line tools and apply a brush to it (#613) | n/a |
| Text-on-path, regions combine, reference calibrate pick | `path_text_tool.rs`, `regions.rs` | Click picks, not drags; reached by selecting with `]` / `[` | yes |

Where a row says "dialog", the dialog's fields are named controls (see `ACCESSIBILITY.md`), so a screen reader and speech commands reach them.
