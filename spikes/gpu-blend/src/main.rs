// SPDX-License-Identifier: AGPL-3.0-or-later

//! #565 spike. Native: `gpu-blend-spike check|fail|app <out.txt>`:
//!   check – every blend mode against tiny-skia, then frame times off screen
//!           at 1080p and 4K, and the raster renderer on the same scene
//!   fail  – what a lost device, an impossible size and bad WGSL do
//!   app   – an egui paint callback in a real window, vsync off, zooming
//! On the web it runs the `app` part and logs its lines to the console.

mod gpu;

use eframe::egui;
use gpu::{Blender, scene};
use std::sync::{Arc, Mutex};
use web_time::Instant;

const WARM: usize = 60;
const FRAMES: usize = 240;
const CASES: [(usize, usize); 5] = [(0, 0), (2, 1000), (5, 1000), (12, 1000), (5, 5000)];

#[derive(Default)]
struct Shared {
    blender: Option<Blender>,
    want: Option<(usize, usize)>,
    /// CPU time spent encoding, s.
    cpu: f64,
}

struct Callback {
    shared: Arc<Mutex<Shared>>,
    size: (u32, u32),
    zoom: f32,
    format: wgpu::TextureFormat,
}

impl egui_wgpu::CallbackTrait for Callback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _: &egui_wgpu::ScreenDescriptor,
        enc: &mut wgpu::CommandEncoder,
        _: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let t0 = Instant::now();
        let mut s = self.shared.lock().unwrap();
        let want = s.want.take();
        let b = s
            .blender
            .get_or_insert_with(|| Blender::new(device, self.format));
        if let Some((l, d)) = want {
            b.upload(device, &scene(l, d));
        }
        b.resize(device, self.size);
        let z = self.zoom;
        let scale = [2.0 / 1000.0 * z, -2.0 / 600.0 * z];
        b.encode(device, queue, enc, scale, [-z, z]);
        s.cpu += t0.elapsed().as_secs_f64();
        Vec::new()
    }

    fn paint(
        &self,
        _: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _: &egui_wgpu::CallbackResources,
    ) {
        if let Some(b) = &self.shared.lock().unwrap().blender {
            b.show(pass);
        }
    }
}

struct App {
    shared: Arc<Mutex<Shared>>,
    case: usize,
    frame: usize,
    last: Option<Instant>,
    times: Vec<f64>,
    lines: Vec<String>,
    out: Option<String>,
    adapter: String,
}

fn say(line: &str) {
    #[cfg(target_arch = "wasm32")]
    web_sys::console::log_1(&format!("GPUBLEND {line}").into());
    #[cfg(not(target_arch = "wasm32"))]
    println!("{line}");
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, out: Option<String>) -> Self {
        let adapter = cc.wgpu_render_state.as_ref().map_or_else(
            || "no wgpu".to_owned(),
            |r| {
                let i = r.adapter.get_info();
                format!(
                    "{:?} {} (max texture {})",
                    i.backend,
                    i.name,
                    r.device.limits().max_texture_dimension_2d
                )
            },
        );
        say(&adapter);
        Self {
            shared: Arc::default(),
            case: 0,
            frame: 0,
            last: None,
            times: Vec::new(),
            lines: vec![adapter.clone()],
            out,
            adapter,
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let now = Instant::now();
        if let Some(l) = self.last {
            if self.frame > WARM {
                self.times.push((now - l).as_secs_f64() * 1e3);
            }
        }
        self.last = Some(now);
        let ppp = ui.ctx().pixels_per_point();
        let rect = ui.max_rect();
        let size = (
            (rect.width() * ppp).round().max(1.0) as u32,
            (rect.height() * ppp).round().max(1.0) as u32,
        );
        let Some(&(layers, discs)) = CASES.get(self.case) else {
            ui.label(self.lines.join("\n"));
            return;
        };
        if self.frame == 0 {
            let mut s = self.shared.lock().unwrap();
            s.want = Some((layers, discs));
            s.cpu = 0.0;
        }
        if layers > 0
            && let Some(rs) = frame.wgpu_render_state()
        {
            let zoom = 1.0 + (self.frame as f32 / 40.0).sin().abs();
            ui.painter().add(egui_wgpu::Callback::new_paint_callback(
                rect,
                Callback {
                    shared: self.shared.clone(),
                    size,
                    zoom,
                    format: rs.target_format,
                },
            ));
        }
        self.frame += 1;
        if self.frame > WARM + FRAMES {
            self.times.sort_by(f64::total_cmp);
            let n = self.times.len();
            let mean = self.times.iter().sum::<f64>() / n as f64;
            let s = self.shared.lock().unwrap();
            let line = format!(
                "{layers} layers x {discs} discs ({} triangles), {}x{}: frame mean {mean:.2} ms, p95 {:.2} ms; encode {:.3} ms CPU; targets {:.0} MB",
                layers * discs * 48,
                size.0,
                size.1,
                self.times[n * 95 / 100],
                s.cpu * 1e3 / self.frame as f64,
                if layers == 0 {
                    0.0
                } else {
                    s.blender.as_ref().map_or(0.0, |b| b.bytes as f64 / 1e6)
                },
            );
            drop(s);
            say(&line);
            self.lines.push(line);
            self.times.clear();
            self.frame = 0;
            self.case += 1;
            if self.case == CASES.len() {
                say("DONE");
                if let Some(out) = &self.out {
                    let _ = std::fs::write(out, self.lines.join("\n"));
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        let _ = &self.adapter;
        ui.ctx().request_repaint();
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {
    use wasm_bindgen_futures::wasm_bindgen::JsCast;
    wasm_bindgen_futures::spawn_local(async {
        let win = web_sys::window().unwrap();
        // ?gl for WebGL2 only.
        let gl = win.location().search().unwrap().contains("gl");
        let canvas = win.document().unwrap().get_element_by_id("c").unwrap();
        let mut opts = eframe::WebOptions::default();
        if gl && let egui_wgpu::WgpuSetup::CreateNew(s) = &mut opts.wgpu_options.wgpu_setup {
            s.instance_descriptor.backends = wgpu::Backends::GL;
        }
        let r = eframe::WebRunner::new()
            .start(
                canvas.dyn_into::<web_sys::HtmlCanvasElement>().unwrap(),
                opts,
                Box::new(|cc| Ok(Box::new(App::new(cc, None)))),
            )
            .await;
        if let Err(e) = r {
            web_sys::console::log_2(&"GPUBLEND failed to start".into(), &e);
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = args.get(2).cloned().unwrap_or_else(|| "out.txt".to_owned());
    match args.get(1).map(String::as_str) {
        Some("app") => {
            let mut o = eframe::NativeOptions {
                viewport: egui::ViewportBuilder::default().with_inner_size([1600.0, 900.0]),
                ..Default::default()
            };
            o.wgpu_options.surface.present_mode = wgpu::PresentMode::AutoNoVsync;
            let r = eframe::run_native(
                "gpu-blend",
                o,
                Box::new(move |cc| Ok(Box::new(App::new(cc, Some(out))))),
            );
            if let Err(e) = r {
                println!("failed to start: {e}");
            }
        }
        Some("fail") => headless::fail(),
        _ => headless::check(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod headless {
    use super::*;
    use tiny_skia as ts;

    const MODES: [(&str, ts::BlendMode); 12] = [
        ("Normal", ts::BlendMode::SourceOver),
        ("Multiply", ts::BlendMode::Multiply),
        ("Screen", ts::BlendMode::Screen),
        ("Overlay", ts::BlendMode::Overlay),
        ("Darken", ts::BlendMode::Darken),
        ("Lighten", ts::BlendMode::Lighten),
        ("Difference", ts::BlendMode::Difference),
        ("Exclusion", ts::BlendMode::Exclusion),
        ("Hue", ts::BlendMode::Hue),
        ("Saturation", ts::BlendMode::Saturation),
        ("Color", ts::BlendMode::Color),
        ("Luminosity", ts::BlendMode::Luminosity),
    ];

    fn device() -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
        let inst = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let a = pollster::block_on(inst.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .expect("an adapter");
        let (d, q) =
            pollster::block_on(a.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let i = a.get_info();
        println!("{:?} {} {}", i.backend, i.name, i.driver_info);
        (a, d, q)
    }

    /// A 256 × 256 picture of many colours, premultiplied.
    fn picture(seed: u32, alpha: impl Fn(u32, u32) -> u8) -> Vec<u8> {
        let mut v = Vec::with_capacity(256 * 256 * 4);
        for y in 0..256u32 {
            for x in 0..256u32 {
                let h = (x * 73 + y * 151 + seed).wrapping_mul(2_654_435_761);
                let a = u32::from(alpha(x, y));
                for k in 0..3 {
                    v.push((((h >> (k * 8)) & 255) * a / 255) as u8);
                }
                v.push(a as u8);
            }
        }
        v
    }

    /// The W3C compositing formulas in f64, premultiplied 0..1.
    fn reference(d: &[u8], s: &[u8], mode: usize, o: f64) -> [f64; 4] {
        let un = |p: &[u8], k: usize| {
            if p[3] == 0 {
                0.0
            } else {
                f64::from(p[k]) / f64::from(p[3])
            }
        };
        let (ab, as_) = (f64::from(d[3]) / 255.0, f64::from(s[3]) / 255.0 * o);
        let cb = [un(d, 0), un(d, 1), un(d, 2)];
        let cs = [un(s, 0), un(s, 1), un(s, 2)];
        let lum = |c: [f64; 3]| 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
        let min = |c: [f64; 3]| c[0].min(c[1]).min(c[2]);
        let max = |c: [f64; 3]| c[0].max(c[1]).max(c[2]);
        let set_lum = |c: [f64; 3], l: f64| {
            let dl = l - lum(c);
            let mut c = c.map(|v| v + dl);
            let (l, n, x) = (lum(c), min(c), max(c));
            if n < 0.0 {
                c = c.map(|v| l + (v - l) * l / (l - n));
            }
            if x > 1.0 {
                c = c.map(|v| l + (v - l) * (1.0 - l) / (x - l));
            }
            c
        };
        let sat = |c: [f64; 3]| max(c) - min(c);
        let set_sat = |c: [f64; 3], s: f64| {
            let (n, x) = (min(c), max(c));
            c.map(|v| if x > n { (v - n) * s / (x - n) } else { 0.0 })
        };
        let each = |f: &dyn Fn(f64, f64) -> f64| [0, 1, 2].map(|k| f(cb[k], cs[k]));
        let mixed = match mode {
            1 => each(&|b, s| b * s),
            2 => each(&|b, s| b + s - b * s),
            3 => each(&|b, s| {
                if b <= 0.5 {
                    2.0 * b * s
                } else {
                    let t = 2.0 * b - 1.0;
                    s + t - s * t
                }
            }),
            4 => each(&f64::min),
            5 => each(&f64::max),
            6 => each(&|b, s| (b - s).abs()),
            7 => each(&|b, s| b + s - 2.0 * b * s),
            8 => set_lum(set_sat(cs, sat(cb)), lum(cb)),
            9 => set_lum(set_sat(cb, sat(cs)), lum(cb)),
            10 => set_lum(cs, lum(cb)),
            11 => set_lum(cb, lum(cs)),
            _ => cs,
        };
        let out =
            |k: usize| as_ * (1.0 - ab) * cs[k] + as_ * ab * mixed[k] + (1.0 - as_) * ab * cb[k];
        [out(0), out(1), out(2), as_ + ab - as_ * ab]
    }

    pub fn check() {
        let (_, device, queue) = device();
        let mut b = Blender::new(&device, gpu::FMT);
        let opaque = picture(1, |_, _| 255);
        let soft = picture(7, |x, y| ((x + y) / 2) as u8);
        let soft2 = picture(11, |x, y| ((x ^ y) & 255) as u8);
        for (name, d, s, o) in [
            ("opaque on opaque", &opaque, &picture(5, |_, _| 255), 1.0f32),
            ("soft on opaque, 80 %", &opaque, &soft, 0.8),
            ("soft on soft, 80 %", &soft2, &soft, 0.8),
        ] {
            println!("{name}: largest channel difference from the exact W3C formula, of 255");
            for (i, (m, mode)) in MODES.iter().enumerate() {
                let got = b.combine(&device, &queue, (256, 256), d, s, i as u32, o);
                let mut want = ts::PixmapMut::from_bytes(Vec::leak(d.to_vec()), 256, 256).unwrap();
                let src = ts::PixmapRef::from_bytes(s, 256, 256).unwrap();
                let paint = ts::PixmapPaint {
                    opacity: o,
                    blend_mode: *mode,
                    quality: ts::FilterQuality::Nearest,
                };
                want.draw_pixmap(0, 0, src, &paint, ts::Transform::identity(), None);
                let exact: Vec<f64> = d
                    .chunks(4)
                    .zip(s.chunks(4))
                    .flat_map(|(d, s)| reference(d, s, i, f64::from(o)))
                    .collect();
                let off = |got: &[u8]| {
                    let e: Vec<f64> = got
                        .iter()
                        .zip(&exact)
                        .map(|(g, e)| (f64::from(*g) - e * 255.0).abs())
                        .collect();
                    let max = e.iter().copied().fold(0.0, f64::max);
                    (max, e.iter().filter(|v| **v > 2.0).count())
                };
                let ((gm, gn), (tm, tn)) = (off(&got), off(want.data_mut()));
                println!(
                    "  {m:<11} GPU {gm:>6.2} ({gn} over 2)   tiny-skia {tm:>6.2} ({tn} over 2)  of {}",
                    got.len()
                );
            }
        }
        for size in [(1920, 1088), (3840, 2176)] {
            for (layers, discs) in [(2, 1000), (5, 1000), (12, 1000), (5, 5000), (12, 5000)] {
                let sc = scene(layers, discs);
                let t0 = Instant::now();
                b.upload(&device, &sc);
                b.resize(&device, size);
                let up = t0.elapsed().as_secs_f64() * 1e3;
                let mut t = Vec::new();
                for k in 0..60 {
                    let z = 1.0 + k as f32 / 60.0;
                    let t0 = Instant::now();
                    let mut enc = device.create_command_encoder(&Default::default());
                    b.encode(
                        &device,
                        &queue,
                        &mut enc,
                        [2.0 / 1000.0 * z, -2.0 / 600.0 * z],
                        [-z, z],
                    );
                    queue.submit([enc.finish()]);
                    let _ = device.poll(wgpu::PollType::wait_indefinitely());
                    t.push(t0.elapsed().as_secs_f64() * 1e3);
                }
                t.sort_by(f64::total_cmp);
                println!(
                    "GPU {}x{} {layers} layers x {discs}: median {:.2} ms, p95 {:.2} ms; upload {up:.1} ms; targets {:.0} MB, vertices {:.0} MB",
                    size.0,
                    size.1,
                    t[30],
                    t[57],
                    b.bytes as f64 / 1e6,
                    sc.iter().map(|l| l.verts.len() * 24).sum::<usize>() as f64 / 1e6
                );
            }
        }
        // The raster way, at the product's 4 MP limit: 2667 × 1500.
        for (layers, discs) in [(2, 1000), (5, 1000), (12, 1000), (5, 5000), (12, 5000)] {
            let sc = scene(layers, discs);
            let t0 = Instant::now();
            let (w, h) = (2667, 1500);
            let mut page = ts::Pixmap::new(w, h).unwrap();
            let k = w as f32 / 1000.0;
            for l in &sc {
                let mut p = ts::Pixmap::new(w, h).unwrap();
                for disc in l.verts.chunks(48 * 3) {
                    let (c, e) = (disc[0].pos, disc[1].pos);
                    let path = ts::PathBuilder::from_circle(c[0] * k, c[1] * k, (e[0] - c[0]) * k);
                    let q = disc[0].colour;
                    let mut paint = ts::Paint::default();
                    paint.set_color(ts::Color::from_rgba(q[0], q[1], q[2], 1.0).unwrap());
                    if let Some(path) = path {
                        p.fill_path(
                            &path,
                            &paint,
                            ts::FillRule::EvenOdd,
                            ts::Transform::identity(),
                            None,
                        );
                    }
                }
                let paint = ts::PixmapPaint {
                    opacity: l.opacity,
                    blend_mode: MODES[l.mode as usize].1,
                    quality: ts::FilterQuality::Nearest,
                };
                page.draw_pixmap(0, 0, p.as_ref(), &paint, ts::Transform::identity(), None);
            }
            println!(
                "Raster {w}x{h} {layers} layers x {discs}: {:.0} ms; peak {:.0} MB",
                t0.elapsed().as_secs_f64() * 1e3,
                f64::from(w * h) * 4.0 * 2.0 / 1e6
            );
        }
    }

    pub fn fail() {
        let (_, device, _queue) = device();
        let max = device.limits().max_texture_dimension_2d;
        println!("max texture {max}");
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut b = Blender::new(&device, gpu::FMT);
        b.resize(&device, (max + 1, 64));
        println!(
            "too large a target: caught = {}",
            pollster::block_on(scope.pop()).is_some()
        );
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let _ = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl("fn nope( {".into()),
        });
        println!(
            "bad shader: caught = {}",
            pollster::block_on(scope.pop()).is_some()
        );
        let lost = Arc::new(Mutex::new(None));
        let l = lost.clone();
        device.set_device_lost_callback(move |r, _| *l.lock().unwrap() = Some(format!("{r:?}")));
        device.destroy();
        let _ = device.poll(wgpu::PollType::Poll);
        println!("lost device: callback = {:?}", lost.lock().unwrap());
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut b = Blender::new(&device, gpu::FMT);
        b.resize(&device, (64, 64));
        println!(
            "work on a lost device: no panic; error = {}",
            pollster::block_on(scope.pop()).is_some()
        );
    }
}
