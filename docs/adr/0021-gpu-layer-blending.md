# ADR-0021: GPU layer blending: a wgpu paint callback beside the Raster preview

- **Status:** Accepted 2026-12-09, with the step 3 measurements below. The owner chose option B on 2026-12-02 (#565): GPU blending as an option in Preferences, Raster the default; and on 2026-12-09 the memory cap: 512 MB on a discrete GPU, 256 MB on an integrated one. **macOS and Linux: not yet measured.**
- **Date:** 2026-12-01
- **Spec:** `docs/SPEC.md §3` (frame budget, targets), `§6.3` (layer blending); ADR 0001 (egui painter, wgpu callback as escape hatch), ADR 0019 decision 6
- **Issue:** Nerdtisan/Locus#565 (blending #459)

## Context

Layer blending on the canvas is drawn in software into one picture of the view, at most 4 MP, and redrawn when the view settles (**Raster preview**). It can't follow a zoom. The owner wants **GPU blending** as the other choice in Preferences, if a spike shows it works: smooth, the same colours, on Windows, macOS, Linux and the web, with a safe fallback.

## Options

- **A. Raster only.** What exists.
- **B. wgpu paint callback.** egui's own device and frame: each blended layer is drawn (4× MSAA) into an off-screen texture, then combined with what is under it by a full-screen shader pass, ping-ponging between two pictures; the last one is drawn into the canvas. All 12 modes in one shader, by the W3C formulas.
- **C. Fixed-function GPU blend states.** No extra textures, but only Normal, Multiply, Screen, Darken and Lighten can be expressed, and not with transparency.

## Measurements

Spike `spikes/gpu-blend/` (wgpu 29.0.4 and egui 0.35, as the app). Host: Windows 11, Ryzen 9 9950X3D, RTX 5080. Release build from `locus-dev`; web build with trunk, Chrome headless. Scene: layers of 1 000 or 5 000 discs of 48 triangles, zooming every frame.

### The same colours?

65 536 colour pairs per mode, against an exact f64 reference (largest difference of 255):

| | GPU | tiny-skia (Raster preview and PNG export) |
|---|---|---|
| Normal, Multiply, Screen, Overlay, Darken, Lighten, Difference, Exclusion | 0.56 | 0.50 |
| Hue | **0.56** | **82** (5.7 % of channels over 2) |
| Saturation | **0.56** | **154** (5.4 %) |
| Color | **0.56** | **122** (6.4 %) |
| Luminosity | **0.56** | **60** (1.6 %) |

(Opaque on opaque; see-through layers give 0.56 for the GPU, and up to 85 for tiny-skia in the same four modes.)

**The GPU is exact. tiny-skia 0.11.4 has a bug** in its four non-separable modes: `clip_color` tests the largest channel where the formula tests the smallest (`mx.cmp_ge` for `mn.cmp_ge`, `pipeline/highp.rs`), so a colour that falls below zero is cut off instead of being moved towards its luminosity. **PNG export and the Raster preview are wrong in those four modes today**; SVG and PDF, drawn by other programs, aren't. That needs its own fix whatever is decided here. (Fixed by #614: those four modes are computed by Locus; tiny-skia 0.12.0 still has the bug.)

### Speed

| | 2 layers × 1 000 | 5 × 1 000 | 12 × 1 000 | 5 × 5 000 (1.2 M triangles) |
|---|---|---|---|---|
| Raster, 4 MP (one picture) | 61 ms | 156 ms | 410 ms | 404 ms |
| GPU off screen, 1080p, encode to finished | 0.25 ms | 0.45 ms | 0.91 ms | 1.07 ms |
| GPU off screen, 4K | 0.44 ms | 0.94 ms | 2.12 ms | 2.68 ms |
| In an egui window, 1600 × 900, vsync off (empty frame 0.17 ms) | 0.24 ms | 0.38 ms | 0.73 ms | 0.82 ms |
| Same, DX12 (empty 0.20 ms) | 0.79 ms | 0.75 ms | 1.16 ms | 1.19 ms |
| Web, WebGL2, 60 Hz (empty 16.68 ms) | 16.68 ms | 16.68 ms | 16.68 ms | 16.68 ms |
| Web, WebGL2, uncapped (empty 0.22 ms) | 0.24 ms | 0.26 ms | 0.38 ms | 0.74 ms |
| Web, WebGPU, uncapped (empty 0.32 ms) | 0.18 ms | 0.16 ms | 0.18 ms | 0.17 ms |
| Web, **no graphics card** (SwiftShader) | 4.6 ms, p95 53 ms | 87 ms | 211 ms | not finished |

The uncapped web numbers may not include the graphics card's own time (browsers don't wait for it; WebGPU's plainly don't), so they only show that the processor side is small. The 60 Hz row shows nothing was dropped.

### Memory

28 bytes a pixel: 40 MB at 1600 × 900, 58 MB at 1080p, 234 MB at 4K, whatever the number of layers. Triangles: 24 bytes a vertex, 7 MB for 2 000 discs, 86 MB for 25 000 (unindexed here; indexed would be about a third).

### Failure

| What | Result |
|---|---|
| Canvas larger than the card's textures (8 192) | caught by an error scope |
| Shader that doesn't compile | caught by an error scope |
| Device lost | the lost callback is called; work after it gives an error, no panic |

Without an error scope, wgpu's default is to panic, so every resource has to be made inside one. When the device that egui itself uses is lost, the whole window is lost with it, GPU blending or not: that is today's behaviour, and autosave's job.

### Not measured

- **macOS, Linux, and integrated graphics.** Only one, fast, graphics card was at hand. The code uses only what WebGL2 guarantees, and the 4K figure leaves a factor of 6 to 16 ms on this card; a card 10 times slower is fine at 1080p and not at 4K with many layers.
- **Triangulating real regions.** The discs were fans. Region fills have holes and curves; the app has only a scanline filler. Triangles have to be made when the document changes (not when the view does), by a tessellator or stencil-then-cover. This is the largest piece of work left.
- **Gradients and strokes.** Gradients would be evaluated in the shader from their stops; strokes use the existing cached meshes (`StrokeMesh`).

## Decision

**Option B, as the second choice in Preferences, with Raster still the default** until it has run on more machines.

- Offered only when the adapter is a real graphics card (`device_type` not `Cpu`), the canvas fits its textures and the targets stay under the cap (512 MB on a discrete card, 256 MB on an integrated one; step 3); otherwise greyed out with the reason, as Preferences already does.
- Everything is made inside error scopes. The first error, or three frames over 33 ms in a row, drops to Raster for the session and says so once. Nothing in the document depends on it.
- Colours: a test compares the shader's formulas (a CPU copy, checked against the reference above) with the PNG writer's, within 1 of 255, in all 12 modes. It can only pass once the tiny-skia bug is worked around.
- Machine output and export stay as they are.

## Progress (#565)

1. **The scene** (`locus-export::gpu_scene`, no GPU types, wasm32-clean): built from the same `ExportModel` as the PNG writer, grouped as it groups. Fills are even-odd stencil fans, strokes non-zero fans of their outlines, gradients evaluated per pixel with a 256-texel colour ramp. Tested: the stencil covers exactly what the PNG writer fills (a ring, a bow tie, a square with a hole); gradients match the document's within 1 of 255; the combine formula matches the PNG writer's within 1 of 255 in all 12 modes. A stroke thinner than a pixel is not widened to one as the PNG writer does; the renderer gets each stroke's width for that.
2. **The wgpu callback** (`locus-app`, `views/canvas/blend_gpu.rs`, through eframe's own `egui_wgpu` and `wgpu`, so no new dependency).
   - Each group is drawn into a 4× multisampled picture by stencil then cover, then combined with what is under it in one full-screen pass, ping-ponging between two pictures. The last picture is drawn into the canvas rectangle.
   - The scene is uploaded once per document state, and each frame only the view changes.
   - Our own work runs inside validation and out-of-memory error scopes, and is recorded into a command buffer of its own, which is dropped on an error. The first error stops GPU blending for the session, and the status bar says so once. On the web, the answer comes later, so GPU blending stops from the next frame; a browser reports such an error to the console rather than closing the page.
   - Three slow frames (over 33 ms) in a row also stop it. Only frames drawn back to back while the view moves count, so pauses in the user's input don't. On a 30 Hz display every frame is 33.3 ms, so GPU blending would stop there.
   - It is used only when the adapter isn't `Cpu`, the canvas fits the largest texture, and the pictures stay under 256 MB. Otherwise, the Raster preview draws.
   - **Memory, measured against the estimate above:** the stencil adds 16 bytes a pixel, so 44 bytes in all: 89 MB at 1080p, and 365 MB for a canvas the size of a 4K screen. A canvas that large is over the 256 MB cap, so it draws with Raster. Whether to raise the cap is a decision for step 3.
   - Tested without a GPU: the shaders parse and validate with naga, the uniform layouts match the shaders, the combine shader's formulas are `gpu_scene::blend`'s, and the view transform and the slow-frame rule are checked.
   - Not readied at start until step 3 offers it.
3. **Switched on in Preferences** (Edit > Preferences > Layer blending), Raster still the default; the choice is saved with the app's settings. Measured with `locus --gpu-check <dir> [file]`, which draws with the canvas's own pipelines off screen on every adapter wgpu finds, on the owner's PC (Windows 11; the integrated Radeon was already enabled, and nothing in the BIOS, drivers or settings was changed). Drawing: a gradient backdrop and 12 layers, one per blend mode, every other one at 60 % opacity, filled and stroked (24 groups, 77 154 fan vertices).

   | ms per frame, waited for | 1920 × 1080 | 2560 × 1440 | 3840 × 2160 |
   |---|---|---|---|
   | RTX 5080, Vulkan | 1.3 | 1.8 | 3.5 |
   | RTX 5080, DX12 | 1.4 | 1.9 | 3.1 |
   | RTX 5080, GL | 2.9 | 3.8 | 6.8 |
   | Radeon integrated, DX12 | 28 | 60 | 167 |
   | Radeon integrated, Vulkan | 62 | 106 | 226 |
   | Raster preview, per view | ~210 | ~380 | ~830 |

   - **Memory**, by the driver allocator's own report: 99, 176 and 384 MB allocated at those three sizes (reserved in 256 MB blocks: 256, 512, 768 MB). The estimate the cap is checked against is within 15 % of that.
   - **Against Raster, pixel by pixel:** mean difference 0.10–0.17 of 255 on every adapter, 0.4 % of pixels off by more than 16, all at shape edges (antialiasing) or 1-level banding in gradients. Zoomed out 10×, the mean is 0.014. Strokes thinner than a pixel stay unbroken but are fainter than Raster's, which widens them to a pixel; on screen the canvas's own outlines are drawn over both, and no line vanished.
   - **The memory cap, decided by the owner on 2026-12-09:** the off-screen pictures may take at most **512 MB on a discrete GPU and 256 MB on an integrated one** (`MAX_TARGET_BYTES` in `blend_gpu.rs`, one pair of constants; the device type picks one). Over the cap, the canvas draws with the Raster preview at today's speed, and Preferences says why. The other options were 256 MB everywhere (a 4K canvas would draw with Raster, about 830 ms a view) and 512 MB everywhere.
     **Why there is a cap at all:**
     - GPU blending shares egui's own device. An out-of-memory error inside our error scopes is caught, but if the device itself is lost, the whole window goes with it, not only the blending.
     - An integrated GPU has no memory of its own: its pictures come out of the system's RAM, beside the document and every other program.
     - On Windows, WDDM pages graphics memory to system memory silently when a card is over-committed: no error comes back, frames just get slow, for every program using the card.
     - wgpu doesn't report how much memory an adapter has (`AdapterInfo` has no size), so the cap can't scale with the card; the device type is the nearest thing it does report.
     With 512 MB, a 4K canvas (384 MB measured) draws on a discrete card in 3.5 ms. An integrated card is limited to about 2560 × 1600, and is too slow at that size anyway (60 ms a frame here).
   - The integrated card is over 33 ms a frame at 2560 × 1440, so there the slow-frame rule hands back to Raster after three moving frames, as intended.
   - **Fixed on the way:** uniform records now step by the device's offset alignment (NVIDIA on Vulkan needs 64; they were 96 bytes apart, and every frame was refused). A stroked whole circle drew as a disc, on the GPU and in PNG export: #692, fixed in `locus-export`. Choosing Raster again left the GPU's last frame drawn over it, frozen at its old view; now it is dropped.
   - **macOS, Linux and the web: not yet measured** on real hardware with this build.

## Questions for the owner

1. **Go ahead with GPU blending** as an option (about three PRs: triangles, the callback, the fallback and tests), or stay with Raster, which is right and only slower to settle?
2. **Fix the four wrong modes** in PNG export and the Raster preview first? Proposed: yes, by doing those four modes ourselves; it changes PNGs people have already exported with them.
3. If built: Raster as the default (proposed), or GPU where it is available?

## Consequences

- No new dependency: `wgpu` and `egui-wgpu` come with eframe, and are used through its re-exports (`eframe::egui_wgpu`, `eframe::wgpu`).
- The egui upgrade (#397) touches the callback trait: a small, known place.
- Two renderers have to agree for good; the test above is what keeps them so.
- Revisit if the fill tessellator turns out slower than 16 ms for a 500-region edit, or if integrated graphics miss the budget at 1080p.
