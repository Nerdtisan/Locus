// SPDX-License-Identifier: AGPL-3.0-or-later
//! Layer blending by the graphics card (#565, ADR 0021): **GPU blending**.
//! It draws the [`Scene`] that `locus_export::gpu_scene` builds from the
//! document, on eframe's own wgpu device, through an egui paint callback:
//!
//! - Each [`Group`](locus_export::gpu_scene::Group) is drawn into an
//!   off-screen 4× multisampled picture, each shape by stencil then cover.
//! - The group is combined with what is under it in one full-screen pass
//!   (the W3C formulas, as [`blend`](locus_export::gpu_scene::blend)),
//!   ping-ponging between two pictures.
//! - The last picture is drawn into the canvas rectangle.
//!
//! The scene is uploaded once per document state; each frame only the view
//! changes, so zooming and panning stay smooth.
//!
//! **Safety (ADR 0021).** Everything this module makes or records runs
//! inside wgpu error scopes. The first error, or three slow frames in a
//! row while the view moves, stops it for the session; the canvas then
//! draws with the Raster preview, and the status bar says so once. It is
//! used only when the device isn't a software renderer, the canvas fits the
//! card's largest texture and its pictures stay under the cap for its kind
//! of card ([`MAX_TARGET_BYTES`]).
//! Nothing in the document or the exports depends on it.

use egui::Rect;
use locus_export::gpu_scene::{Paint, RAMP, Rule, Scene};
use std::sync::{Arc, Mutex};
use wgpu::util::DeviceExt as _;

use eframe::egui_wgpu::{self, wgpu};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod check;

/// The off-screen pictures' format: sRGB-encoded bytes, as the PNG writer's.
const PICTURE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Stencil (with a depth aspect nothing uses): available everywhere.
const STENCIL: wgpu::TextureFormat = wgpu::TextureFormat::Depth24PlusStencil8;
/// Samples per pixel of a group's picture.
const SAMPLES: u32 = 4;
/// Most bytes the off-screen pictures may take (ADR 0021): on a card with
/// memory of its own, then on one that shares the system's (an integrated
/// GPU, too slow at those sizes anyway). wgpu doesn't report a card's memory,
/// so its kind stands in. Measured on #565: a 4K canvas holds 384 MB and
/// draws in 3.5 ms on a discrete card; an out-of-memory error stops GPU
/// blending for the session and Raster takes over.
pub(crate) const MAX_TARGET_BYTES: (u64, u64) = (512 * 1024 * 1024, 256 * 1024 * 1024);
/// Most bytes of per-shape paint data in one scene.
const MAX_SHAPE_BYTES: u64 = 64 * 1024 * 1024;
/// A frame slower than this, seconds, counts as slow (ADR 0021).
const SLOW_FRAME: f64 = 0.033;
/// This many slow frames in a row stop GPU blending (ADR 0021).
const SLOW_FRAMES: u32 = 3;
/// Bytes of one shape's paint, as `shapes.wgsl` lays out `Shape`.
const SHAPE_SIZE: u64 = 96;
/// Bytes of one group's combine settings (`combine.wgsl`'s `Combine`).
const COMBINE_SIZE: u64 = 16;

/// What this device can do, found once at start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Caps {
    /// Largest texture side.
    max_side: u32,
    /// Dynamic uniform offsets are multiples of this.
    align: u64,
    /// Largest buffer.
    max_buffer: u64,
    /// Most bytes the pictures may take on this card.
    max_target: u64,
}

/// The GPU side of the canvas's blending, kept with the Raster preview.
#[derive(Clone)]
pub(crate) struct GpuBlend {
    /// What the device can do, or why GPU blending can't be used here.
    caps: Result<Caps, &'static str>,
    /// Set by the paint callback on its first error: shared with it.
    fault: Arc<Mutex<Option<String>>>,
    /// The fault has been said in the status bar.
    told: bool,
    /// The scene drawn, what it was built from, and its generation (the
    /// callback uploads a scene again only when this changes).
    scene: Option<(super::blend_raster::Of, u64, Arc<Scene>)>,
    generation: u64,
    slow: SlowWatch,
    /// This frame's drawing, if the canvas is drawn by the GPU.
    pub(super) frame: Option<Frame>,
    /// eframe's device and the sample count of egui's own pass, until the
    /// first frame GPU blending draws readies its pipelines: so a start
    /// that never uses it compiles nothing.
    device: Option<(egui_wgpu::RenderState, u32)>,
}

impl Default for GpuBlend {
    fn default() -> Self {
        Self {
            caps: Err("Not available: Locus isn't drawing with a graphics device."),
            fault: Arc::default(),
            told: false,
            scene: None,
            generation: 0,
            slow: SlowWatch::default(),
            frame: None,
            device: None,
        }
    }
}

impl std::fmt::Debug for GpuBlend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuBlend")
            .field("caps", &self.caps)
            .field("drawing", &self.frame.is_some())
            .finish_non_exhaustive()
    }
}

impl GpuBlend {
    /// Looks at eframe's device: can GPU blending use it? `msaa` is the
    /// sample count of egui's own pass. Nothing is made on the device yet.
    pub(crate) fn probe(rs: &egui_wgpu::RenderState, msaa: u32) -> Self {
        let mut me = Self::default();
        if rs.adapter.get_info().device_type == wgpu::DeviceType::Cpu {
            me.caps = Err("Not available: this computer draws with a software renderer.");
            return me;
        }
        me.caps = Ok(caps_of(&rs.device, rs.adapter.get_info().device_type));
        me.device = Some((rs.clone(), msaa));
        me
    }

    /// Why GPU blending can't be used on this computer at all, if it can't.
    pub(crate) fn unavailable(&self) -> Option<&'static str> {
        self.caps.err()
    }

    /// Readies the pipelines on the first frame GPU blending draws; `false`
    /// if the device refused them, which stops it for the session.
    fn start(&mut self) -> bool {
        let Some((rs, msaa)) = self.device.take() else {
            return self.caps.is_ok();
        };
        let Ok(caps) = self.caps else { return false };
        let scope = Scopes::push(&rs.device);
        let gpu = Gpu::new(&rs.device, rs.target_format, msaa, caps, self.fault.clone());
        if let Err(e) = scope.pop(&self.fault) {
            tracing::warn!("GPU blending couldn't start: {e}");
            self.stop("the graphics device refused its pipelines");
            return false;
        }
        rs.renderer.write().callback_resources.insert(gpu);
        true
    }

    /// Why GPU blending can't draw a canvas of `size` pixels now, if it
    /// can't: the canvas then draws with the Raster preview.
    pub(crate) fn why_not(&self, size: (u32, u32)) -> Option<&'static str> {
        let caps = match self.caps {
            Ok(c) => c,
            Err(why) => return Some(why),
        };
        if self.faulted() {
            return Some("Stopped for this session after a graphics problem.");
        }
        if size.0 > caps.max_side || size.1 > caps.max_side {
            return Some("The canvas is larger than the graphics card's largest picture.");
        }
        if target_bytes(size) > caps.max_target {
            return Some(
                "The canvas needs more graphics memory than GPU blending may use (512 MB, or 256 MB on built-in graphics), so the Raster preview draws it.",
            );
        }
        None
    }

    fn faulted(&self) -> bool {
        self.fault.lock().map_or(true, |f| f.is_some())
    }

    /// The status-bar line for a fault, once.
    pub(super) fn take_notice(&mut self) -> Option<String> {
        if self.told || !self.faulted() {
            return None;
        }
        self.told = true;
        Some("GPU blending stopped for this session; the Raster preview draws the blended layers instead.".to_owned())
    }

    /// Stops GPU blending for the session.
    fn stop(&self, why: &str) {
        if let Ok(mut f) = self.fault.lock()
            && f.is_none()
        {
            *f = Some(why.to_owned());
        }
    }

    /// Readies this frame's drawing of `model` (built from `of`) on a
    /// canvas `rect` at `ppp` pixels a point; `false` if the GPU can't draw
    /// it, and the Raster preview should.
    pub(super) fn ready(
        &mut self,
        model: &locus_export::ExportModel,
        of: super::blend_raster::Of,
        camera: &crate::view::View,
        rect: Rect,
        ppp: f32,
        now: f64,
    ) -> bool {
        self.frame = None;
        let Some(size) = pixels(rect, ppp) else {
            return false;
        };
        if self.why_not(size).is_some() {
            return false;
        }
        let Ok(caps) = self.caps else { return false };
        if !self.start() {
            return false;
        }
        if self.scene.as_ref().is_none_or(|(o, ..)| *o != of) {
            self.generation += 1;
            let scene = Scene::build(model, of.strokes);
            self.scene = Some((of, self.generation, Arc::new(scene)));
        }
        let Some((_, generation, scene)) = &self.scene else {
            return false;
        };
        if !fits(scene, caps) {
            return false;
        }
        let (generation, scene) = (*generation, scene.clone());
        if self.slow.frame(now, camera) {
            self.stop("three slow frames in a row");
            return false;
        }
        self.frame = Some(Frame {
            scene,
            generation,
            size,
            view: clip_transform(camera, rect, scene_origin(&self.scene)),
        });
        true
    }

    /// The view changed this frame: draw the next one at once, so the
    /// slow-frame watch times frames back to back.
    pub(super) fn moving(&self) -> bool {
        self.slow.moved
    }

    /// Nothing to blend: forget the scene.
    pub(super) fn idle(&mut self) {
        self.scene = None;
        self.frame = None;
        self.slow = SlowWatch::default();
    }
}

fn caps_of(device: &wgpu::Device, kind: wgpu::DeviceType) -> Caps {
    let limits = device.limits();
    Caps {
        max_side: limits.max_texture_dimension_2d,
        align: stride(limits.min_uniform_buffer_offset_alignment),
        max_buffer: limits.max_buffer_size,
        max_target: max_target(kind),
    }
}

/// The picture cap for a kind of card: only a discrete one has memory of
/// its own to spare.
fn max_target(kind: wgpu::DeviceType) -> u64 {
    match kind {
        wgpu::DeviceType::DiscreteGpu => MAX_TARGET_BYTES.0,
        _ => MAX_TARGET_BYTES.1,
    }
}

fn scene_origin(scene: &Option<(super::blend_raster::Of, u64, Arc<Scene>)>) -> locus_geom::Vec2 {
    scene
        .as_ref()
        .map_or(locus_geom::Vec2::ZERO, |(_, _, s)| s.origin)
}

/// Can the device hold `scene`? Its vertices are capped by the scene
/// itself ([`locus_export::gpu_scene::MAX_VERTICES`]).
fn fits(scene: &Scene, caps: Caps) -> bool {
    let shapes = scene.groups.iter().map(|g| g.shapes.len()).sum::<usize>() as u64;
    let gradients = gradient_rows(scene);
    let vertex_bytes = scene.vertices as u64 * 8;
    !scene.cut
        && shapes * caps.align <= MAX_SHAPE_BYTES.min(caps.max_buffer)
        && vertex_bytes <= caps.max_buffer
        && gradients <= u64::from(caps.max_side)
}

fn gradient_rows(scene: &Scene) -> u64 {
    scene
        .groups
        .iter()
        .flat_map(|g| &g.shapes)
        .filter(|s| matches!(s.paint, Paint::Gradient(_)))
        .count() as u64
}

/// The canvas's size in pixels, as egui gives the callback its viewport.
fn pixels(rect: Rect, ppp: f32) -> Option<(u32, u32)> {
    let (w, h) = (
        (f64::from(rect.width()) * f64::from(ppp)).round(),
        (f64::from(rect.height()) * f64::from(ppp)).round(),
    );
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let px = |v: f64| v.min(f64::from(u32::MAX)) as u32;
    Some((px(w), px(h)))
}

/// Bytes of the off-screen pictures for a canvas of `size` pixels: the
/// multisampled colour and stencil, the group's resolved picture and the
/// two the groups are combined into.
pub(crate) fn target_bytes((w, h): (u32, u32)) -> u64 {
    let px = u64::from(w) * u64::from(h);
    px * 4 * u64::from(SAMPLES) * 2 + px * 4 * 3
}

/// Scene point to clip space, for the canvas `rect` seen through
/// `camera`: `[m.x, m.y, m.z, m.w, t.x, t.y, 0, 0]` as `shapes.wgsl`'s
/// `View`. Worked in `f64` from the scene's origin, so far from the page's
/// zero a view keeps its precision.
fn clip_transform(camera: &crate::view::View, rect: Rect, origin: locus_geom::Vec2) -> [f32; 8] {
    let k = camera.pt_per_mm;
    let sx = 2.0 * k / f64::from(rect.width());
    let sy = 2.0 * k / f64::from(rect.height());
    let d = origin - camera.center;
    #[allow(clippy::cast_possible_truncation)]
    let f = |v: f64| v as f32;
    [f(sx), 0.0, 0.0, f(sy), f(d.x * sx), f(d.y * sy), 0.0, 0.0]
}

/// The blend mode's number in `combine.wgsl`.
pub(crate) fn mode_index(mode: locus_doc::BlendMode) -> u32 {
    use locus_doc::BlendMode as M;
    match mode {
        M::Normal => 0,
        M::Multiply => 1,
        M::Screen => 2,
        M::Overlay => 3,
        M::Darken => 4,
        M::Lighten => 5,
        M::Difference => 6,
        M::Exclusion => 7,
        M::Hue => 8,
        M::Saturation => 9,
        M::Color => 10,
        M::Luminosity => 11,
    }
}

/// Times frames while the view moves (ADR 0021's "three frames over 33 ms
/// in a row"). Only back-to-back frames count: while the view moves the
/// canvas asks for the next frame at once, so the time between two such
/// frames is what one frame costs, not a pause in the user's input.
#[derive(Debug, Clone, Copy, Default)]
struct SlowWatch {
    /// The last frame's time and view, and whether it asked for this one.
    last: Option<(f64, crate::view::View)>,
    moved: bool,
    run: u32,
}

impl SlowWatch {
    /// A frame drawn at `now` with `view`; `true` once [`SLOW_FRAMES`] in a
    /// row took longer than [`SLOW_FRAME`].
    fn frame(&mut self, now: f64, view: &crate::view::View) -> bool {
        let timed = match self.last {
            Some((then, _)) if self.moved => Some(now - then),
            _ => None,
        };
        match timed {
            Some(dt) if dt > SLOW_FRAME => self.run += 1,
            _ => self.run = 0,
        }
        self.moved = self.last.is_some_and(|(_, v)| v != *view);
        self.last = Some((now, *view));
        self.run >= SLOW_FRAMES
    }
}

/// One frame's drawing: what the paint callback is given.
#[derive(Clone)]
pub(super) struct Frame {
    scene: Arc<Scene>,
    generation: u64,
    size: (u32, u32),
    view: [f32; 8],
}

impl Frame {
    /// A frame left over from earlier, for tests.
    #[cfg(test)]
    pub(super) fn stale() -> Self {
        Self {
            scene: Arc::default(),
            generation: 1,
            size: (8, 8),
            view: [0.0; 8],
        }
    }

    pub(super) fn callback(&self, rect: Rect) -> egui::PaintCallback {
        egui_wgpu::Callback::new_paint_callback(rect, self.clone())
    }
}

impl egui_wgpu::CallbackTrait for Frame {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &egui_wgpu::ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        resources
            .get_mut::<Gpu>()
            .and_then(|gpu| gpu.prepare(device, queue, self))
            .into_iter()
            .collect()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &egui_wgpu::CallbackResources,
    ) {
        if let Some(gpu) = resources.get::<Gpu>() {
            gpu.show(pass);
        }
    }
}

/// Validation and out-of-memory scopes around our own GPU work.
struct Scopes {
    validation: wgpu::ErrorScopeGuard,
    memory: wgpu::ErrorScopeGuard,
}

impl Scopes {
    fn push(device: &wgpu::Device) -> Self {
        Self {
            validation: device.push_error_scope(wgpu::ErrorFilter::Validation),
            memory: device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
        }
    }

    /// Pops both (innermost first). On the desktop wgpu answers at once:
    /// an error is returned. On the web the answer comes later: it sets
    /// `fault` when it does, which stops GPU blending from the next frame.
    #[cfg(not(target_arch = "wasm32"))]
    fn pop(self, _fault: &Arc<Mutex<Option<String>>>) -> Result<(), wgpu::Error> {
        let memory = self.memory.pop();
        let validation = self.validation.pop();
        let mut first = Ok(());
        for answer in [now(memory), now(validation)] {
            if let Some(e) = answer
                && first.is_ok()
            {
                first = Err(e);
            }
        }
        first
    }

    #[cfg(target_arch = "wasm32")]
    fn pop(self, fault: &Arc<Mutex<Option<String>>>) -> Result<(), wgpu::Error> {
        let memory = self.memory.pop();
        let validation = self.validation.pop();
        let fault = fault.clone();
        wasm_bindgen_futures::spawn_local(async move {
            for e in [memory.await, validation.await].into_iter().flatten() {
                tracing::warn!("GPU blending stopped: {e}");
                if let Ok(mut f) = fault.lock()
                    && f.is_none()
                {
                    *f = Some("a graphics error".to_owned());
                }
            }
        });
        Ok(())
    }
}

/// A scope's answer, asked once without waiting: wgpu on the desktop has
/// it ready; one not ready counts as no error.
#[cfg(not(target_arch = "wasm32"))]
fn now(answer: impl Future<Output = Option<wgpu::Error>>) -> Option<wgpu::Error> {
    let mut answer = std::pin::pin!(answer);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match answer.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(e) => e,
        std::task::Poll::Pending => None,
    }
}

/// The scene on the GPU.
struct Uploaded {
    generation: u64,
    vertices: wgpu::Buffer,
    shapes: wgpu::BindGroup,
    combines: wgpu::BindGroup,
    groups: Vec<GroupDraw>,
    /// Kept alive while bound.
    _buffers: [wgpu::Buffer; 2],
    _ramp: wgpu::Texture,
}

struct GroupDraw {
    combine_offset: u32,
    shapes: Vec<ShapeDraw>,
}

struct ShapeDraw {
    fan: std::ops::Range<u32>,
    offset: u32,
    rule: Rule,
}

/// The off-screen pictures for one canvas size.
struct Target {
    size: (u32, u32),
    msaa: wgpu::TextureView,
    stencil: wgpu::TextureView,
    picture: [wgpu::TextureView; 2],
    /// The pictures themselves, for reading one back (the check).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    textures: [wgpu::Texture; 2],
    /// Combines into picture `1 - i` from picture `i` and the group's.
    combine: [wgpu::BindGroup; 2],
    show: [wgpu::BindGroup; 2],
    group: wgpu::TextureView,
}

/// Pipelines and the scene: in egui's callback resources.
struct Gpu {
    caps: Caps,
    fan: wgpu::RenderPipeline,
    /// Even-odd, then non-zero.
    cover: [wgpu::RenderPipeline; 2],
    combine: wgpu::RenderPipeline,
    show: wgpu::RenderPipeline,
    shape_layout: wgpu::BindGroupLayout,
    pictures_layout: wgpu::BindGroupLayout,
    combine_layout: wgpu::BindGroupLayout,
    show_layout: wgpu::BindGroupLayout,
    view: wgpu::Buffer,
    view_bind: wgpu::BindGroup,
    scene: Option<Uploaded>,
    target: Option<Target>,
    /// The picture to show this frame.
    shown: Option<usize>,
    fault: Arc<Mutex<Option<String>>>,
    /// The driver's own words for the first error, for the check's report
    /// (the app logs them instead).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    detail: Mutex<Option<String>>,
}

fn uniform_entry(binding: u32, dynamic: Option<u64>) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: dynamic.is_some(),
            min_binding_size: dynamic.and_then(wgpu::BufferSize::new),
        },
        count: None,
    }
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn texture(
    device: &wgpu::Device,
    (w, h): (u32, u32),
    format: wgpu::TextureFormat,
    samples: u32,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("locus-blend"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: samples,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

fn view_of(t: &wgpu::Texture) -> wgpu::TextureView {
    t.create_view(&wgpu::TextureViewDescriptor::default())
}

fn clear<'a>(
    view: &'a wgpu::TextureView,
    resolve: Option<&'a wgpu::TextureView>,
) -> wgpu::RenderPassColorAttachment<'a> {
    wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: resolve,
        ops: wgpu::Operations {
            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            store: if resolve.is_some() {
                wgpu::StoreOp::Discard
            } else {
                wgpu::StoreOp::Store
            },
        },
    }
}

impl Gpu {
    fn new(
        device: &wgpu::Device,
        out: wgpu::TextureFormat,
        msaa: u32,
        caps: Caps,
        fault: Arc<Mutex<Option<String>>>,
    ) -> Self {
        let layout = |entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("locus-blend"),
                entries,
            })
        };
        let view_layout = layout(&[uniform_entry(0, None)]);
        let shape_layout = layout(&[uniform_entry(0, Some(SHAPE_SIZE)), texture_entry(1)]);
        let pictures_layout = layout(&[texture_entry(0), texture_entry(1)]);
        let combine_layout = layout(&[uniform_entry(0, Some(COMBINE_SIZE))]);
        let show_layout = layout(&[texture_entry(0)]);
        let pipeline_layout = |groups: &[&wgpu::BindGroupLayout]| {
            let groups: Vec<Option<&wgpu::BindGroupLayout>> =
                groups.iter().copied().map(Some).collect();
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("locus-blend"),
                bind_group_layouts: &groups,
                immediate_size: 0,
            })
        };
        let module = |src: &str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("locus-blend"),
                source: wgpu::ShaderSource::Wgsl(src.into()),
            })
        };
        let shapes = module(include_str!("gpu/shapes.wgsl"));
        let combine = module(include_str!("gpu/combine.wgsl"));
        let show = module(include_str!("gpu/show.wgsl"));
        let face = |pass| wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::Always,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: pass,
        };
        // Winding: front faces count up, back faces down, wrapping; the low
        // bit is then the even-odd parity.
        let wind = wgpu::StencilState {
            front: face(wgpu::StencilOperation::IncrementWrap),
            back: face(wgpu::StencilOperation::DecrementWrap),
            read_mask: 0xff,
            write_mask: 0xff,
        };
        // Paint where the count passes the rule, and zero it under the box
        // either way, ready for the next shape.
        let test = |read_mask| {
            let f = wgpu::StencilFaceState {
                compare: wgpu::CompareFunction::NotEqual,
                fail_op: wgpu::StencilOperation::Zero,
                depth_fail_op: wgpu::StencilOperation::Zero,
                pass_op: wgpu::StencilOperation::Zero,
            };
            wgpu::StencilState {
                front: f,
                back: f,
                read_mask,
                write_mask: 0xff,
            }
        };
        let depth_stencil = |stencil| wgpu::DepthStencilState {
            format: STENCIL,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil,
            bias: wgpu::DepthBiasState::default(),
        };
        let over = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        struct Spec<'a> {
            layout: &'a wgpu::PipelineLayout,
            module: &'a wgpu::ShaderModule,
            vs: &'a str,
            fs: &'a str,
            buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
            format: wgpu::TextureFormat,
            samples: u32,
            blend: Option<wgpu::BlendState>,
            writes: wgpu::ColorWrites,
            stencil: Option<wgpu::DepthStencilState>,
        }
        let pipeline = |s: Spec<'_>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("locus-blend"),
                layout: Some(s.layout),
                vertex: wgpu::VertexState {
                    module: s.module,
                    entry_point: Some(s.vs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: s.buffers,
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: s.stencil,
                multisample: wgpu::MultisampleState {
                    count: s.samples,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: s.module,
                    entry_point: Some(s.fs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: s.format,
                        blend: s.blend,
                        write_mask: s.writes,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let fan_layout = pipeline_layout(&[&view_layout]);
        let cover_layout = pipeline_layout(&[&view_layout, &shape_layout]);
        let combine_pl = pipeline_layout(&[&pictures_layout, &combine_layout]);
        let show_pl = pipeline_layout(&[&show_layout]);
        let attrs = wgpu::vertex_attr_array![0 => Float32x2];
        let fan_buffers = [Some(wgpu::VertexBufferLayout {
            array_stride: 8,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &attrs,
        })];
        let fan = pipeline(Spec {
            layout: &fan_layout,
            module: &shapes,
            vs: "vs_fan",
            fs: "fs_fan",
            buffers: &fan_buffers,
            format: PICTURE,
            samples: SAMPLES,
            blend: None,
            writes: wgpu::ColorWrites::empty(),
            stencil: Some(depth_stencil(wind)),
        });
        let cover = [1, 0xff].map(|mask| {
            pipeline(Spec {
                layout: &cover_layout,
                module: &shapes,
                vs: "vs_cover",
                fs: "fs_cover",
                buffers: &[],
                format: PICTURE,
                samples: SAMPLES,
                blend: over,
                writes: wgpu::ColorWrites::ALL,
                stencil: Some(depth_stencil(test(mask))),
            })
        });
        let combine = pipeline(Spec {
            layout: &combine_pl,
            module: &combine,
            vs: "vs",
            fs: "fs",
            buffers: &[],
            format: PICTURE,
            samples: 1,
            blend: None,
            writes: wgpu::ColorWrites::ALL,
            stencil: None,
        });
        let show = pipeline(Spec {
            layout: &show_pl,
            module: &show,
            vs: "vs",
            fs: "fs",
            buffers: &[],
            format: out,
            samples: msaa.max(1),
            blend: over,
            writes: wgpu::ColorWrites::ALL,
            stencil: None,
        });
        let view = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("locus-blend"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let view_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("locus-blend"),
            layout: &view_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: view.as_entire_binding(),
            }],
        });
        Self {
            caps,
            fan,
            cover,
            combine,
            show,
            shape_layout,
            pictures_layout,
            combine_layout,
            show_layout,
            view,
            view_bind,
            scene: None,
            target: None,
            shown: None,
            fault,
            detail: Mutex::new(None),
        }
    }

    fn faulted(&self) -> bool {
        self.fault.lock().map_or(true, |f| f.is_some())
    }

    fn stop(&self, e: &wgpu::Error) {
        tracing::warn!("GPU blending stopped: {e}");
        if let Ok(mut d) = self.detail.lock()
            && d.is_none()
        {
            *d = Some(e.to_string());
        }
        if let Ok(mut f) = self.fault.lock()
            && f.is_none()
        {
            *f = Some("a graphics error".to_owned());
        }
    }

    /// Records this frame's drawing; `None` when nothing is to be drawn.
    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &Frame,
    ) -> Option<wgpu::CommandBuffer> {
        self.shown = None;
        if self.faulted() {
            return None;
        }
        let scope = Scopes::push(device);
        let recorded = self.record(device, queue, frame);
        if let Err(e) = scope.pop(&self.fault) {
            self.stop(&e);
            self.shown = None;
            return None;
        }
        recorded
    }

    fn record(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &Frame,
    ) -> Option<wgpu::CommandBuffer> {
        if self
            .scene
            .as_ref()
            .is_none_or(|u| u.generation != frame.generation)
        {
            self.scene = Some(self.upload(device, queue, frame)?);
        }
        if self.target.as_ref().is_none_or(|t| t.size != frame.size) {
            self.target = Some(self.make_target(device, frame.size));
        }
        let (scene, target) = (self.scene.as_ref()?, self.target.as_ref()?);
        let view: Vec<u8> = frame.view.iter().flat_map(|v| v.to_ne_bytes()).collect();
        queue.write_buffer(&self.view, 0, &view);
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("locus-blend"),
        });
        drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("locus-blend"),
            color_attachments: &[Some(clear(&target.picture[0], None))],
            ..Default::default()
        }));
        let mut at = 0;
        for group in &scene.groups {
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("locus-blend"),
                    color_attachments: &[Some(clear(&target.msaa, Some(&target.group)))],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &target.stencil,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(0),
                            store: wgpu::StoreOp::Discard,
                        }),
                    }),
                    ..Default::default()
                });
                pass.set_bind_group(0, &self.view_bind, &[]);
                pass.set_vertex_buffer(0, scene.vertices.slice(..));
                pass.set_stencil_reference(0);
                for s in &group.shapes {
                    pass.set_pipeline(&self.fan);
                    pass.draw(s.fan.clone(), 0..1);
                    let cover = match s.rule {
                        Rule::EvenOdd => &self.cover[0],
                        Rule::NonZero => &self.cover[1],
                    };
                    pass.set_pipeline(cover);
                    pass.set_bind_group(1, &scene.shapes, &[s.offset]);
                    pass.draw(0..6, 0..1);
                }
            }
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("locus-blend"),
                color_attachments: &[Some(clear(&target.picture[1 - at], None))],
                ..Default::default()
            });
            pass.set_pipeline(&self.combine);
            pass.set_bind_group(0, &target.combine[at], &[]);
            pass.set_bind_group(1, &scene.combines, &[group.combine_offset]);
            pass.draw(0..3, 0..1);
            drop(pass);
            at = 1 - at;
        }
        self.shown = Some(at);
        Some(enc.finish())
    }

    fn upload(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &Frame,
    ) -> Option<Uploaded> {
        let scene = &frame.scene;
        let align = self.caps.align;
        let mut vertices: Vec<u8> = Vec::with_capacity(scene.vertices * 8);
        let mut shape_bytes: Vec<u8> = Vec::new();
        let mut combine_bytes: Vec<u8> = Vec::new();
        let mut ramp: Vec<u8> = Vec::new();
        let mut groups = Vec::with_capacity(scene.groups.len());
        let mut first = 0_u32;
        for group in &scene.groups {
            let combine_offset = u32::try_from(combine_bytes.len()).ok()?;
            let mut record = Vec::with_capacity(COMBINE_SIZE as usize);
            record.extend(mode_index(group.blend).to_ne_bytes());
            record.extend(group.opacity.to_ne_bytes());
            pad_to(&mut record, align);
            combine_bytes.extend(record);
            let mut shapes = Vec::with_capacity(group.shapes.len());
            for shape in &group.shapes {
                for p in &shape.fan {
                    vertices.extend(p[0].to_ne_bytes());
                    vertices.extend(p[1].to_ne_bytes());
                }
                let n = u32::try_from(shape.fan.len()).ok()?;
                let offset = u32::try_from(shape_bytes.len()).ok()?;
                let row = u32::try_from(ramp.len() / (RAMP * 4)).ok()?;
                let mut record = shape_record(shape, row);
                pad_to(&mut record, align);
                shape_bytes.extend(record);
                if let Paint::Gradient(g) = &shape.paint {
                    ramp.extend(g.ramp.iter().flatten());
                }
                shapes.push(ShapeDraw {
                    fan: first..first + n,
                    offset,
                    rule: shape.rule,
                });
                first += n;
            }
            groups.push(GroupDraw {
                combine_offset,
                shapes,
            });
        }
        // Never an empty buffer or texture.
        if vertices.is_empty() {
            vertices.resize(8, 0);
        }
        if shape_bytes.is_empty() {
            shape_bytes.resize(align as usize, 0);
        }
        if combine_bytes.is_empty() {
            combine_bytes.resize(align as usize, 0);
        }
        if ramp.is_empty() {
            ramp.resize(RAMP * 4, 0);
        }
        let buffer = |contents: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("locus-blend"),
                contents,
                usage,
            })
        };
        let vertex_buffer = buffer(&vertices, wgpu::BufferUsages::VERTEX);
        let shape_buffer = buffer(&shape_bytes, wgpu::BufferUsages::UNIFORM);
        let combine_buffer = buffer(&combine_bytes, wgpu::BufferUsages::UNIFORM);
        let rows = u32::try_from(ramp.len() / (RAMP * 4)).ok()?;
        let width = u32::try_from(RAMP).ok()?;
        let ramp_texture = texture(
            device,
            (width, rows),
            PICTURE,
            1,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        queue.write_texture(
            ramp_texture.as_image_copy(),
            &ramp,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: None,
            },
            ramp_texture.size(),
        );
        let ramp_view = view_of(&ramp_texture);
        let bind = |layout, entries: &[wgpu::BindGroupEntry<'_>]| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("locus-blend"),
                layout,
                entries,
            })
        };
        let shapes = bind(
            &self.shape_layout,
            &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: dynamic(&shape_buffer, SHAPE_SIZE),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&ramp_view),
                },
            ],
        );
        let combines = bind(
            &self.combine_layout,
            &[wgpu::BindGroupEntry {
                binding: 0,
                resource: dynamic(&combine_buffer, COMBINE_SIZE),
            }],
        );
        Some(Uploaded {
            generation: frame.generation,
            vertices: vertex_buffer,
            shapes,
            combines,
            groups,
            _buffers: [shape_buffer, combine_buffer],
            _ramp: ramp_texture,
        })
    }

    fn make_target(&self, device: &wgpu::Device, size: (u32, u32)) -> Target {
        use wgpu::TextureUsages as U;
        let msaa = texture(device, size, PICTURE, SAMPLES, U::RENDER_ATTACHMENT);
        let stencil = texture(device, size, STENCIL, SAMPLES, U::RENDER_ATTACHMENT);
        let used = U::RENDER_ATTACHMENT | U::TEXTURE_BINDING;
        let group = view_of(&texture(device, size, PICTURE, 1, used));
        let textures = [
            texture(device, size, PICTURE, 1, used | U::COPY_SRC),
            texture(device, size, PICTURE, 1, used | U::COPY_SRC),
        ];
        let picture = [view_of(&textures[0]), view_of(&textures[1])];
        let pictures = |dst: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("locus-blend"),
                layout: &self.pictures_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(dst),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&group),
                    },
                ],
            })
        };
        let show = |p: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("locus-blend"),
                layout: &self.show_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(p),
                }],
            })
        };
        Target {
            size,
            msaa: view_of(&msaa),
            stencil: view_of(&stencil),
            combine: [pictures(&picture[0]), pictures(&picture[1])],
            show: [show(&picture[0]), show(&picture[1])],
            picture,
            textures,
            group,
        }
    }

    /// The picture last recorded, read back as premultiplied RGBA8 (the
    /// check compares it with the Raster preview's).
    #[cfg(not(target_arch = "wasm32"))]
    fn read_back(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Vec<u8>> {
        let (at, target) = (self.shown?, self.target.as_ref()?);
        let texture = &target.textures[at];
        let (w, h) = target.size;
        let row = (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("locus-blend"),
            size: u64::from(row) * u64::from(h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        enc.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        queue.submit([enc.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        let data = buffer.slice(..).get_mapped_range().ok()?;
        let (row, line) = (row as usize, w as usize * 4);
        let mut out = Vec::with_capacity(line * h as usize);
        for y in 0..h as usize {
            out.extend_from_slice(data.get(y * row..y * row + line)?);
        }
        Some(out)
    }

    /// Draws the combined picture into egui's pass, the viewport being the
    /// canvas.
    fn show(&self, pass: &mut wgpu::RenderPass<'static>) {
        let (Some(at), Some(target)) = (self.shown, &self.target) else {
            return;
        };
        pass.set_pipeline(&self.show);
        pass.set_bind_group(0, &target.show[at], &[]);
        pass.draw(0..3, 0..1);
    }
}

/// A shape's paint as `shapes.wgsl`'s `Shape`: [`SHAPE_SIZE`] bytes.
fn shape_record(shape: &locus_export::gpu_scene::Shape, row: u32) -> Vec<u8> {
    let mut f = [0.0_f32; 20];
    f[0..2].copy_from_slice(&shape.lo);
    f[2..4].copy_from_slice(&shape.hi);
    let mut kind = 0_u32;
    match &shape.paint {
        Paint::Solid(c) => f[4..8].copy_from_slice(c),
        Paint::Gradient(g) => {
            kind = g.kind + 1;
            f[8..10].copy_from_slice(&g.from);
            f[10..12].copy_from_slice(&g.to);
            f[12..16].copy_from_slice(&g.to_frame[0..4]);
            f[16..18].copy_from_slice(&g.to_frame[4..6]);
            f[18] = g.ratio;
            f[19] = g.opacity;
        }
    }
    let mut out: Vec<u8> = f.iter().flat_map(|v| v.to_ne_bytes()).collect();
    out.extend(kind.to_ne_bytes());
    out.extend(row.to_ne_bytes());
    out.extend([0_u8; 8]);
    out
}

/// The first `size` bytes of `b`, at a dynamic offset.
fn dynamic(b: &wgpu::Buffer, size: u64) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
        buffer: b,
        offset: 0,
        size: wgpu::BufferSize::new(size),
    })
}

/// The step between records in a uniform buffer bound at a dynamic offset:
/// a record's size rounded up to a multiple of the device's alignment, as
/// every offset must be one (64 on NVIDIA's Vulkan driver, where 96 failed).
fn stride(min_alignment: u32) -> u64 {
    SHAPE_SIZE.next_multiple_of(u64::from(min_alignment.max(1)))
}

fn pad_to(record: &mut Vec<u8>, align: u64) {
    let n = usize::try_from(align).unwrap_or(256);
    let size = record.len().div_ceil(n) * n;
    record.resize(size, 0);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use locus_doc::BlendMode;

    /// Every shader parses and validates (no GPU needed): naga is what
    /// wgpu compiles them with.
    /// #565: every dynamic offset is a multiple of the device's alignment
    /// and holds a whole record.
    #[test]
    fn the_record_stride_respects_the_alignment() {
        for (min, want) in [(256, 256), (64, 128), (32, 96), (16, 96), (1, 96), (0, 96)] {
            let s = stride(min);
            assert_eq!(s, want, "alignment {min}");
            assert!(s >= SHAPE_SIZE && s.is_multiple_of(u64::from(min.max(1))));
        }
    }

    #[test]
    fn the_shaders_are_valid_wgsl() {
        use wgpu::naga;
        for (name, src) in [
            ("shapes", include_str!("gpu/shapes.wgsl")),
            ("combine", include_str!("gpu/combine.wgsl")),
            ("show", include_str!("gpu/show.wgsl")),
        ] {
            let module = naga::front::wgsl::parse_str(src)
                .unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(src)));
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::empty(),
            )
            .validate(&module)
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        }
    }

    /// The shape record is laid out as `shapes.wgsl`'s `Shape`.
    #[test]
    fn the_shape_record_matches_the_shader() {
        use wgpu::naga;
        let module = naga::front::wgsl::parse_str(include_str!("gpu/shapes.wgsl")).unwrap();
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap();
        let _ = info;
        let mut layouter = naga::proc::Layouter::default();
        layouter.update(module.to_ctx()).unwrap();
        let (handle, ty) = module
            .types
            .iter()
            .find(|(_, t)| t.name.as_deref() == Some("Shape"))
            .unwrap();
        assert_eq!(u64::from(layouter[handle].size), SHAPE_SIZE);
        let naga::TypeInner::Struct { members, .. } = &ty.inner else {
            panic!("Shape is a struct");
        };
        let at = |name: &str| {
            members
                .iter()
                .find(|m| m.name.as_deref() == Some(name))
                .unwrap()
                .offset
        };
        // Where `shape_record` puts each field.
        assert_eq!(
            [
                at("lo"),
                at("hi"),
                at("colour"),
                at("ga"),
                at("gb"),
                at("m"),
                at("t"),
                at("ratio"),
                at("opacity"),
                at("kind"),
                at("row")
            ],
            [0, 8, 16, 32, 40, 48, 64, 72, 76, 80, 84]
        );
        let combine = naga::front::wgsl::parse_str(include_str!("gpu/combine.wgsl")).unwrap();
        let mut layouter = naga::proc::Layouter::default();
        layouter.update(combine.to_ctx()).unwrap();
        let (handle, _) = combine
            .types
            .iter()
            .find(|(_, t)| t.name.as_deref() == Some("Combine"))
            .unwrap();
        assert_eq!(u64::from(layouter[handle].size), COMBINE_SIZE);
    }

    #[test]
    fn a_shape_record_holds_its_paint() {
        let words = |b: &[u8]| -> Vec<u32> {
            b.as_chunks::<4>()
                .0
                .iter()
                .map(|w| u32::from_ne_bytes(*w))
                .collect()
        };
        let mut shape = locus_export::gpu_scene::Shape {
            rule: Rule::EvenOdd,
            fan: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            lo: [0.0, 0.0],
            hi: [1.0, 1.0],
            paint: Paint::Solid([0.5, 0.25, 1.0, 0.75]),
            stroke_width: None,
        };
        let r = shape_record(&shape, 0);
        assert_eq!(r.len() as u64, SHAPE_SIZE);
        let w = words(&r);
        assert_eq!(f32::from_bits(w[4]), 0.5);
        assert_eq!(f32::from_bits(w[7]), 0.75);
        assert_eq!(w[20], 0, "solid");
        shape.paint = Paint::Gradient(locus_export::gpu_scene::GradientPaint {
            kind: 2,
            ratio: 0.5,
            from: [0.1, 0.2],
            to: [0.9, 0.8],
            to_frame: [1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
            opacity: 0.6,
            ramp: vec![[0; 4]; RAMP],
        });
        let w = words(&shape_record(&shape, 7));
        assert_eq!(w[20], 3, "elliptical is 3 in the shader");
        assert_eq!(w[21], 7, "its ramp row");
        assert_eq!(f32::from_bits(w[8]), 0.1);
        assert_eq!(f32::from_bits(w[17]), 6.0);
        assert_eq!(f32::from_bits(w[18]), 0.5);
        assert_eq!(f32::from_bits(w[19]), 0.6);
    }

    /// The modes are numbered as the combine shader switches on them, and
    /// the shader's formulas are `gpu_scene::blend`'s, one by one.
    #[test]
    fn the_combine_shader_follows_the_processor() {
        let src = include_str!("gpu/combine.wgsl");
        let body = |n: u32| {
            let at = src.find(&format!("case {n}u:")).unwrap();
            src[at..].lines().next().unwrap().to_owned()
        };
        for (mode, formula) in [
            (BlendMode::Multiply, "b * s"),
            (BlendMode::Screen, "b + s - b * s"),
            (BlendMode::Overlay, "hard(s.r, b.r)"),
            (BlendMode::Darken, "min(b, s)"),
            (BlendMode::Lighten, "max(b, s)"),
            (BlendMode::Difference, "abs(b - s)"),
            (BlendMode::Exclusion, "b + s - 2.0 * b * s"),
            (BlendMode::Hue, "set_lum(set_sat(s, sat(b)), lum(b))"),
            (BlendMode::Saturation, "set_lum(set_sat(b, sat(s)), lum(b))"),
            (BlendMode::Color, "set_lum(s, lum(b))"),
            (BlendMode::Luminosity, "set_lum(b, lum(s))"),
        ] {
            let line = body(mode_index(mode));
            assert!(line.contains(formula), "{mode:?}: {line}");
        }
        assert_eq!(mode_index(BlendMode::Normal), 0);
        let all: std::collections::BTreeSet<u32> =
            BlendMode::ALL.iter().map(|m| mode_index(*m)).collect();
        assert_eq!(all.len(), 12);
    }

    /// The caps the user is told about are the ones applied (ADR 0021).
    #[test]
    fn the_help_text_names_the_caps() {
        let caps = [MAX_TARGET_BYTES.0 >> 20, MAX_TARGET_BYTES.1 >> 20];
        let over = GpuBlend {
            caps: Ok(Caps {
                max_side: 1 << 15,
                align: 256,
                max_buffer: 1 << 28,
                max_target: MAX_TARGET_BYTES.0,
            }),
            ..GpuBlend::default()
        }
        .why_not((1 << 14, 1 << 14))
        .unwrap_or_default();
        for text in [crate::settings::BlendRenderer::Gpu.hint(), over] {
            for mb in caps {
                assert!(text.contains(&format!("{mb} MB")), "{text}");
            }
        }
    }

    #[test]
    fn the_pictures_are_bounded() {
        // A 4K canvas fits a discrete card's cap, not an integrated one's;
        // a 2560x1440 one fits both.
        use wgpu::DeviceType as D;
        assert!(target_bytes((3840, 2160)) <= max_target(D::DiscreteGpu));
        assert!(target_bytes((3840, 2160)) > max_target(D::IntegratedGpu));
        assert!(target_bytes((2560, 1440)) <= max_target(D::IntegratedGpu));
        assert_eq!(max_target(D::Other), MAX_TARGET_BYTES.1);
        let gpu = GpuBlend {
            caps: Ok(Caps {
                max_side: 8192,
                align: 256,
                max_buffer: 1 << 28,
                max_target: max_target(D::IntegratedGpu),
            }),
            ..GpuBlend::default()
        };
        assert_eq!(gpu.why_not((1920, 1080)), None);
        assert!(gpu.why_not((3840, 2160)).is_some());
        assert!(gpu.why_not((9000, 10)).is_some());
        assert!(GpuBlend::default().why_not((100, 100)).is_some());
        gpu.stop("test");
        assert!(gpu.why_not((100, 100)).is_some(), "stopped for the session");
    }

    #[test]
    fn three_slow_frames_while_moving_stop_it() {
        let v = |x: f64| crate::view::View {
            center: locus_geom::Vec2::new(x, 0.0),
            ..crate::view::View::default()
        };
        let mut w = SlowWatch::default();
        // Slow, but the view isn't moving: pauses between inputs.
        for (i, t) in [0.0, 1.0, 2.0, 3.0, 4.0].iter().enumerate() {
            assert!(!w.frame(*t, &v(0.0)), "frame {i}");
        }
        // Moving and fast.
        let mut t = 10.0;
        for i in 0..10 {
            t += 0.016;
            assert!(!w.frame(t, &v(f64::from(i))));
        }
        // Moving and slow: the third in a row stops it.
        let mut stopped = Vec::new();
        for i in 10..14 {
            t += 0.05;
            stopped.push(w.frame(t, &v(f64::from(i))));
        }
        assert_eq!(stopped, [false, false, true, true]);
        // One fast frame between resets the count.
        let mut w = SlowWatch::default();
        let mut t = 0.0;
        let mut out = Vec::new();
        for (i, dt) in [0.016, 0.05, 0.05, 0.016, 0.05, 0.05].iter().enumerate() {
            t += dt;
            #[allow(clippy::cast_precision_loss)]
            out.push(w.frame(t, &v(i as f64)));
        }
        assert!(out.iter().all(|s| !s));
    }

    /// The clip transform puts the view's centre in the middle and the
    /// canvas's corners at ±1 (y up, as the page).
    #[test]
    fn the_view_maps_to_clip_space() {
        let rect = Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(400.0, 200.0));
        let camera = crate::view::View {
            center: locus_geom::Vec2::new(50.0, 30.0),
            pt_per_mm: 4.0,
        };
        let origin = locus_geom::Vec2::new(40.0, 25.0);
        let m = clip_transform(&camera, rect, origin);
        let clip = |w: locus_geom::Vec2| {
            #[allow(clippy::cast_possible_truncation)]
            let s = [(w.x - origin.x) as f32, (w.y - origin.y) as f32];
            [
                m[0] * s[0] + m[1] * s[1] + m[4],
                m[2] * s[0] + m[3] * s[1] + m[5],
            ]
        };
        let near =
            |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5;
        assert!(near(clip(camera.center), [0.0, 0.0]));
        // The top-right corner of the canvas.
        let tr = camera.to_world(rect.right_top(), rect);
        assert!(near(clip(tr), [1.0, 1.0]), "{:?}", clip(tr));
        let bl = camera.to_world(rect.left_bottom(), rect);
        assert!(near(clip(bl), [-1.0, -1.0]));
    }
}
