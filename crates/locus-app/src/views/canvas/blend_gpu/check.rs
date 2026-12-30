// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locus --gpu-check <out-dir> [file.locus]` (#565, ADR 0021 step 3): GPU
//! blending measured on every graphics adapter of this computer, off
//! screen, with the very pipelines the canvas uses.
//!
//! For each adapter and canvas size it draws a document (one with all 12
//! blend modes, see-through layers, a gradient and strokes, or the file
//! given), reads the picture back and compares it with the Raster preview's
//! (the PNG writer's) pixel by pixel. It then times frames while zooming,
//! and asks the driver's allocator how much memory GPU blending holds. The
//! report goes to `report.txt` in the out folder, with each comparison's
//! pictures as PNGs. Desktop only; a measuring aid, never run by the app.

use super::{Frame, Gpu, PICTURE, caps_of, clip_transform, target_bytes};
use locus_doc::BlendMode;
use locus_doc::gradient::{Frame as GFrame, Gradient};
use locus_export::ExportModel;
use locus_export::gpu_scene::Scene;
use locus_export::pipeline::{ExportFill, ExportLayer, ExportPath, PathSeg, Shape as Geo};
use locus_geom::{Circle, Line, Vec2};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::wgpu;

/// Canvas sizes measured: 1080p, the owner's 2560-wide screen, and 4K.
const SIZES: [(u32, u32); 3] = [(1920, 1080), (2560, 1440), (3840, 2160)];
/// Frames timed while zooming, at each size.
const ZOOM_FRAMES: usize = 60;

/// Runs the check; the report's text, or why it couldn't run.
pub(crate) fn run(out: &Path, file: Option<&Path>) -> Result<String, String> {
    std::fs::create_dir_all(out).map_err(|e| format!("the out folder: {e}"))?;
    let model = match file {
        Some(f) => {
            let text = std::fs::read_to_string(f).map_err(|e| format!("the file: {e}"))?;
            let doc = locus_doc::file::load(&text).map_err(|e| format!("the file: {e}"))?;
            locus_export::prepare(&doc, false).model
        }
        None => twelve_modes(),
    };
    let scene = Arc::new(Scene::build(&model, true));
    let (lo, hi) = bounds(&scene).ok_or("the document has nothing to blend")?;
    let mut report = String::new();
    let _ = writeln!(
        report,
        "GPU blending check (#565): {} groups, {} fan vertices{}",
        scene.groups.len(),
        scene.vertices,
        if scene.cut { ", CUT SHORT" } else { "" }
    );
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapters = block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    if adapters.is_empty() {
        return Err("no graphics adapter".to_owned());
    }
    for (n, adapter) in adapters.iter().enumerate() {
        let info = adapter.get_info();
        let _ = writeln!(
            report,
            "\n== Adapter {n}: {} ({:?}, {:?}), driver {} {}",
            info.name, info.backend, info.device_type, info.driver, info.driver_info
        );
        if info.device_type == wgpu::DeviceType::Cpu {
            let _ = writeln!(
                report,
                "software renderer: GPU blending is not offered here"
            );
            continue;
        }
        let Ok((device, queue)) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: adapter.limits(),
            ..Default::default()
        })) else {
            let _ = writeln!(report, "no device");
            continue;
        };
        adapter_report(
            &mut report,
            out,
            n,
            info.device_type,
            &device,
            &queue,
            &model,
            &scene,
            lo,
            hi,
        );
    }
    std::fs::write(out.join("report.txt"), &report).map_err(|e| format!("the report: {e}"))?;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn adapter_report(
    report: &mut String,
    out: &Path,
    n: usize,
    kind: wgpu::DeviceType,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    model: &ExportModel,
    scene: &Arc<Scene>,
    lo: Vec2,
    hi: Vec2,
) {
    let errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let e2 = errors.clone();
    device.on_uncaptured_error(Arc::new(move |e| {
        if let Ok(mut v) = e2.lock() {
            v.push(e.to_string());
        }
    }));
    let caps = caps_of(device, kind);
    let fault = Arc::new(Mutex::new(None));
    let mut gpu = Gpu::new(device, PICTURE, 1, caps, fault.clone());
    let allocated = |device: &wgpu::Device| {
        device
            .generate_allocator_report()
            .map(|r| (r.total_allocated_bytes, r.total_reserved_bytes))
    };
    let base = allocated(device);
    for (k, &size) in SIZES.iter().enumerate() {
        let _ = writeln!(
            report,
            "\n-- {}x{}: pictures {} MB (cap {} MB)",
            size.0,
            size.1,
            mb(target_bytes(size)),
            mb(caps.max_target)
        );
        if size.0 > caps.max_side || size.1 > caps.max_side {
            let _ = writeln!(
                report,
                "larger than the largest texture ({})",
                caps.max_side
            );
            continue;
        }
        let (camera, rect) = fit(lo, hi, size);
        #[allow(clippy::cast_possible_truncation)]
        let frame = |camera: &crate::view::View| Frame {
            scene: scene.clone(),
            generation: 1,
            size,
            view: clip_transform(camera, rect, scene.origin),
        };
        // The first frame uploads the scene (once per document state).
        let t = Instant::now();
        let first = draw(&mut gpu, device, queue, &frame(&camera));
        let upload_ms = ms(t);
        let Some(gpu_px) = first.then(|| gpu.read_back(device, queue)).flatten() else {
            let _ = writeln!(report, "nothing drawn: {:?}", fault.lock().ok());
            continue;
        };
        let _ = writeln!(report, "first frame (with upload): {upload_ms:.1} ms");
        if let (Some(b), Some(now)) = (base, allocated(device)) {
            let _ = writeln!(
                report,
                "allocator: {} MB allocated, {} MB reserved (device before: {} / {} MB)",
                mb(now.0),
                mb(now.1),
                mb(b.0),
                mb(b.1)
            );
        } else {
            let _ = writeln!(report, "allocator: no report on this backend");
        }
        // The Raster preview's picture of the same view.
        let (wlo, whi) = (
            camera.to_world(rect.left_bottom(), rect),
            camera.to_world(rect.right_top(), rect),
        );
        let t = Instant::now();
        let raster = locus_export::png::view(model, wlo, whi, size, true);
        let raster_ms = ms(t);
        match raster {
            Some(raster) => {
                let d = Diff::of(&gpu_px, &raster);
                let _ = writeln!(
                    report,
                    "vs Raster ({raster_ms:.0} ms): max {} of 255, mean {:.3}; pixels off by more than 2: {:.3}%, by more than 16: {:.3}%",
                    d.max,
                    d.mean,
                    d.over(2),
                    d.over(16)
                );
                if k == 1 {
                    let name = |what: &str| {
                        out.join(format!("adapter{n}-{}x{}-{what}.png", size.0, size.1))
                    };
                    for (what, px) in [("gpu", &gpu_px), ("raster", &raster)] {
                        if let Some(png) = locus_export::png::encode_premultiplied(px, size) {
                            let _ = std::fs::write(name(what), png);
                        }
                    }
                    if let Some(png) = locus_export::png::encode_premultiplied(&d.picture, size) {
                        let _ = std::fs::write(name("diff-x8"), png);
                    }
                }
            }
            None => {
                let _ = writeln!(report, "Raster couldn't draw this size");
            }
        }
        if k == 1 {
            far_out(
                report, out, n, &mut gpu, device, queue, model, &frame, camera, rect, size,
            );
        }
        // Zooming in and out about the middle, one frame at a time, each
        // waited for: what a frame costs the GPU.
        let mut times = Vec::with_capacity(ZOOM_FRAMES);
        for i in 0..ZOOM_FRAMES {
            #[allow(clippy::cast_precision_loss)]
            let z = 1.0
                + 3.0
                    * (i as f64 / ZOOM_FRAMES as f64 * std::f64::consts::TAU)
                        .sin()
                        .abs();
            let cam = crate::view::View {
                pt_per_mm: camera.pt_per_mm * z,
                ..camera
            };
            let t = Instant::now();
            if !draw(&mut gpu, device, queue, &frame(&cam)) {
                break;
            }
            times.push(ms(t));
        }
        times.sort_by(f64::total_cmp);
        if let (Some(med), Some(p95), Some(max)) = (
            times.get(times.len() / 2),
            times.get(times.len() * 95 / 100),
            times.last(),
        ) {
            let slow = times
                .iter()
                .filter(|t| **t > super::SLOW_FRAME * 1000.0)
                .count();
            let _ = writeln!(
                report,
                "zooming, {} frames: median {med:.2} ms, 95th {p95:.2} ms, max {max:.2} ms; over 33 ms: {slow}",
                times.len()
            );
        }
    }
    if let Ok(e) = errors.lock()
        && !e.is_empty()
    {
        let _ = writeln!(report, "uncaught graphics errors: {}", e.join("; "));
    }
    if let Ok(f) = fault.lock()
        && let Some(f) = f.as_ref()
    {
        let detail = gpu.detail.lock().ok().and_then(|d| d.clone());
        let _ = writeln!(report, "stopped: {f}: {}", detail.unwrap_or_default());
    }
}

/// The same comparison zoomed out ten times, where strokes are thinner than
/// a pixel: the GPU's 4× multisampling can drop them where the Raster
/// preview keeps a faint line (ADR 0021, the sub-pixel stroke note).
#[allow(clippy::too_many_arguments)]
fn far_out(
    report: &mut String,
    out: &Path,
    n: usize,
    gpu: &mut Gpu,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    model: &ExportModel,
    frame: &dyn Fn(&crate::view::View) -> Frame,
    camera: crate::view::View,
    rect: egui::Rect,
    size: (u32, u32),
) {
    let cam = crate::view::View {
        pt_per_mm: camera.pt_per_mm / 10.0,
        ..camera
    };
    if !draw(gpu, device, queue, &frame(&cam)) {
        return;
    }
    let Some(gpu_px) = gpu.read_back(device, queue) else {
        return;
    };
    let (lo, hi) = (
        cam.to_world(rect.left_bottom(), rect),
        cam.to_world(rect.right_top(), rect),
    );
    let Some(raster) = locus_export::png::view(model, lo, hi, size, true) else {
        return;
    };
    let d = Diff::of(&gpu_px, &raster);
    let ink = |px: &[u8]| {
        px.as_chunks::<4>()
            .0
            .iter()
            .map(|p| u64::from(p[3]))
            .sum::<u64>()
    };
    let _ = writeln!(
        report,
        "zoomed out 10x: max {} of 255, mean {:.3}; pixels off by more than 16: {:.3}%; coverage GPU {} vs Raster {}",
        d.max,
        d.mean,
        d.over(16),
        ink(&gpu_px),
        ink(&raster)
    );
    // The middle tenth, where the drawing is.
    let (w, h) = (size.0 as usize, size.1 as usize);
    let (cw, ch) = (w / 8, h / 8);
    let crop = |px: &[u8]| {
        let mut c = Vec::with_capacity(cw * ch * 4);
        for y in (h - ch) / 2..(h + ch) / 2 {
            let x0 = (w - cw) / 2;
            c.extend_from_slice(&px[(y * w + x0) * 4..(y * w + x0 + cw) * 4]);
        }
        c
    };
    #[allow(clippy::cast_possible_truncation)]
    let small = (cw as u32, ch as u32);
    for (what, px) in [("gpu", &gpu_px), ("raster", &raster)] {
        if let Some(png) = locus_export::png::encode_premultiplied(&crop(px), small) {
            let _ = std::fs::write(out.join(format!("adapter{n}-far-{what}.png")), png);
        }
    }
}

/// One frame, recorded, submitted and waited for; `false` if nothing was.
fn draw(gpu: &mut Gpu, device: &wgpu::Device, queue: &wgpu::Queue, frame: &Frame) -> bool {
    let Some(commands) = gpu.prepare(device, queue, frame) else {
        return false;
    };
    queue.submit([commands]);
    device.poll(wgpu::PollType::wait_indefinitely()).is_ok()
}

/// The view that fits `lo`..`hi` in a canvas of `size` pixels, a point a
/// pixel.
fn fit(lo: Vec2, hi: Vec2, size: (u32, u32)) -> (crate::view::View, egui::Rect) {
    #[allow(clippy::cast_precision_loss)]
    let rect =
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size.0 as f32, size.1 as f32));
    let k = (f64::from(rect.width()) / (hi.x - lo.x)).min(f64::from(rect.height()) / (hi.y - lo.y));
    (
        crate::view::View {
            center: (lo + hi) * 0.5,
            pt_per_mm: k,
        },
        rect,
    )
}

/// The drawing's box, page millimetres, with a margin.
fn bounds(scene: &Scene) -> Option<(Vec2, Vec2)> {
    let shapes = scene.groups.iter().flat_map(|g| &g.shapes);
    let (mut lo, mut hi) = (Vec2::new(f64::MAX, f64::MAX), Vec2::new(f64::MIN, f64::MIN));
    for s in shapes {
        lo = Vec2::new(lo.x.min(f64::from(s.lo[0])), lo.y.min(f64::from(s.lo[1])));
        hi = Vec2::new(hi.x.max(f64::from(s.hi[0])), hi.y.max(f64::from(s.hi[1])));
    }
    if !(lo.x < hi.x && lo.y < hi.y) {
        return None;
    }
    let pad = (hi - lo) * 0.05;
    Some((scene.origin + lo - pad, scene.origin + hi + pad))
}

/// Two pictures' difference, channel by channel.
struct Diff {
    max: u8,
    mean: f64,
    /// Each pixel's largest channel difference.
    worst: Vec<u8>,
    /// The difference eight times over, to see where it is.
    picture: Vec<u8>,
}

impl Diff {
    fn of(a: &[u8], b: &[u8]) -> Self {
        let mut worst = Vec::with_capacity(a.len() / 4);
        let mut picture = Vec::with_capacity(a.len());
        let mut sum = 0_u64;
        for (p, q) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
            let d: [u8; 4] = std::array::from_fn(|i| p[i].abs_diff(q[i]));
            sum += d.iter().map(|v| u64::from(*v)).sum::<u64>();
            worst.push(d.into_iter().max().unwrap_or(0));
            let m = d[..3].iter().copied().max().unwrap_or(0).max(d[3]);
            let v = m.saturating_mul(8);
            picture.extend([v, v, v, 255]);
        }
        #[allow(clippy::cast_precision_loss)]
        let mean = sum as f64 / a.len().max(1) as f64;
        Self {
            max: worst.iter().copied().max().unwrap_or(0),
            mean,
            worst,
            picture,
        }
    }

    /// The share of pixels, percent, off by more than `by`.
    fn over(&self, by: u8) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let n = self.worst.iter().filter(|w| **w > by).count() as f64;
        #[allow(clippy::cast_precision_loss)]
        let all = self.worst.len().max(1) as f64;
        100.0 * n / all
    }
}

/// A drawing with every blend mode: a gradient backdrop, then one layer a
/// mode, each a ring of two overlapping discs with a hole, every other one
/// see-through, all outlined.
#[must_use]
pub(crate) fn twelve_modes() -> ExportModel {
    let base = locus_doc::LayerId::new(100);
    let mut backdrop = Gradient::linear_from([20, 120, 220]);
    backdrop.to = Vec2::new(1.0, 1.0);
    let rect = rect_path(0.0, 0.0, 160.0, 120.0);
    let mut model = ExportModel {
        layers: vec![ExportLayer::new(
            base,
            "Backdrop".into(),
            [0, 0, 0],
            locus_doc::Operation::Draw,
        )],
        fills: vec![ExportFill {
            layer: base,
            paths: vec![rect],
            colour: [240, 200, 60],
            opacity: 1.0,
            gradient: Some((
                backdrop,
                GFrame {
                    origin: Vec2::ZERO,
                    ax: Vec2::new(160.0, 0.0),
                    ay: Vec2::new(0.0, 120.0),
                },
            )),
            halftone: None,
            hatch: Vec::new(),
        }],
        ..ExportModel::default()
    };
    for (i, mode) in BlendMode::ALL.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let (x, y) = (25.0 + (i % 4) as f64 * 36.0, 20.0 + (i / 4) as f64 * 38.0);
        let id = locus_doc::LayerId::new(1 + i as u64);
        let mut layer = ExportLayer::new(
            id,
            format!("{mode:?}"),
            [10, 10, 10],
            locus_doc::Operation::Draw,
        );
        layer.blend = *mode;
        layer.opacity = if i % 2 == 0 { 1.0 } else { 0.6 };
        let discs = vec![
            circle_path(x - 6.0, y, 16.0),
            circle_path(x + 6.0, y, 16.0),
            circle_path(x, y, 5.0),
        ];
        layer.paths = discs.clone();
        model.layers.push(layer);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let c = |k: usize| ((i * 67 + k * 91) % 256) as u8;
        model.fills.push(ExportFill {
            layer: id,
            paths: discs,
            colour: [c(0), c(1), c(2)],
            opacity: 1.0,
            gradient: None,
            halftone: None,
            hatch: Vec::new(),
        });
    }
    model
}

fn circle_path(x: f64, y: f64, r: f64) -> ExportPath {
    ExportPath {
        segs: vec![PathSeg {
            entity: locus_doc::EntityId::new(1),
            shape: Geo::Circle(Circle {
                center: Vec2::new(x, y),
                radius: r,
            }),
            reversed: false,
        }],
        closed: true,
        paint: None,
    }
}

fn rect_path(x0: f64, y0: f64, x1: f64, y1: f64) -> ExportPath {
    let v = [
        Vec2::new(x0, y0),
        Vec2::new(x1, y0),
        Vec2::new(x1, y1),
        Vec2::new(x0, y1),
    ];
    ExportPath {
        segs: (0..4)
            .map(|i| PathSeg {
                entity: locus_doc::EntityId::new(2 + i as u64),
                shape: Geo::Line(Line::new(v[i], v[(i + 1) % 4])),
                reversed: false,
            })
            .collect(),
        closed: true,
        paint: None,
    }
}

fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Waits for `f` on this thread.
fn block_on<F: Future>(f: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut cx = std::task::Context::from_waker(&waker);
    let mut f = std::pin::pin!(f);
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The check's drawing has every mode and draws in the Raster preview.
    #[test]
    fn the_check_drawing_has_every_mode() {
        let m = twelve_modes();
        assert_eq!(m.layers.len(), 13);
        let modes: std::collections::BTreeSet<String> =
            m.layers.iter().map(|l| format!("{:?}", l.blend)).collect();
        assert_eq!(modes.len(), 12);
        let scene = Scene::build(&m, true);
        let (lo, hi) = bounds(&scene).unwrap();
        let (camera, rect) = fit(lo, hi, (320, 240));
        let px = locus_export::png::view(
            &m,
            camera.to_world(rect.left_bottom(), rect),
            camera.to_world(rect.right_top(), rect),
            (320, 240),
            true,
        )
        .unwrap();
        assert!(px.iter().any(|v| *v != 0));
        let d = Diff::of(&px, &px);
        assert_eq!((d.max, d.over(0)), (0, 0.0));
    }
}
