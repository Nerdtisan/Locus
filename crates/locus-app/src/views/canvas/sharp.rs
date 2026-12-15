// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sharp SVG pictures (#682): a picture that keeps its SVG is re-drawn at
//! the zoom on screen, so it stays crisp when zoomed in. Its PNG is drawn
//! until then, and whenever a re-draw can't be had.
//!
//! The cost is bounded by the screen, not the zoom: only the visible part
//! (with a margin, so a small pan reuses it) is drawn, at most [`Cap`]
//! pixels. A re-draw starts once the view has been still for
//! [`IDLE_SECONDS`]; zooms fall in √2 steps, so a small zoom reuses the last
//! one. On the desktop it runs on a worker thread; on the web, on the UI
//! thread, with a much smaller cap. A few textures are kept per picture,
//! [`MAX_PER_IMAGE`] at most and [`MAX_TOTAL_PIXELS`] in all.
//!
//! The SVG came from an untrusted file: it is parsed with every #673 check
//! ([`locus_import::svg_picture::sharp_source`]); one that fails is drawn as
//! its PNG only.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Rect, TextureHandle, pos2};
use locus_doc::{LayerId, RefImage};
use locus_import::svg_picture::{SvgTree, draw_part, sharp_source};

/// How long the view stays still before a re-draw, seconds.
pub(crate) const IDLE_SECONDS: f64 = 0.15;
/// Most sharp textures kept for one picture.
pub(crate) const MAX_PER_IMAGE: usize = 2;
/// Most pixels kept in sharp textures in all (64 MP).
pub(crate) const MAX_TOTAL_PIXELS: u64 = 64_000_000;
/// The share of the visible part added on each side, so a small pan reuses
/// the texture.
const MARGIN: f32 = 0.25;

/// The most one re-draw may draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Cap {
    pub pixels: u64,
    pub side: u32,
}

/// Desktop: drawn on a worker thread, so up to 16 MP.
pub(crate) const DESKTOP_CAP: Cap = Cap {
    pixels: 16_000_000,
    side: 4096,
};
/// Web: drawn on the UI thread, so one frame stays short (#682 PR has the
/// timings).
pub(crate) const WEB_CAP: Cap = Cap {
    pixels: 2_000_000,
    side: 4096,
};

/// Which re-draw: a zoom step and a part of the picture (fractions of its
/// width and height, v down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Key {
    /// Picture pixels to screen pixels, in √2 steps: 2^(bucket / 2).
    pub bucket: i32,
    pub uv: [f32; 4],
}

/// A re-draw to make: its key and its size, pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Plan {
    pub key: Key,
    pub w: u32,
    pub h: u32,
}

/// What to re-draw for `img` when its visible part `vis` (UVs, v down) is
/// `screen_px` physical pixels wide and high, or `None` when its PNG is
/// already as sharp as the screen.
pub(crate) fn plan(img: &RefImage, vis: Rect, screen_px: (f32, f32), cap: Cap) -> Option<Plan> {
    let (pw, ph) = (img.width_px as f32, img.height_px as f32);
    let (vw, vh) = (vis.width(), vis.height());
    if !(vw > 0.0 && vh > 0.0 && screen_px.0 > 0.0 && screen_px.1 > 0.0) {
        return None;
    }
    // Screen pixels per PNG pixel; at most 1 the PNG is sharp enough.
    let scale = (screen_px.0 / (vw * pw)).max(screen_px.1 / (vh * ph));
    if !(scale.is_finite() && scale > 1.0) {
        return None;
    }
    let bucket = (2.0 * scale.log2()).ceil() as i32;
    let k = 2f32.powf(bucket as f32 / 2.0);
    // The visible part and a margin, snapped to a power-of-two grid so a
    // small pan asks for the same part.
    let snap = |span: f32| 2f32.powf((span * MARGIN).log2().floor()).max(f32::EPSILON);
    let (gu, gv) = (snap(vw), snap(vh));
    let lo = |x: f32, g: f32| (((x - g) / g).floor() * g).max(0.0);
    let hi = |x: f32, g: f32| (((x + g) / g).ceil() * g).min(1.0);
    let wide = [
        lo(vis.min.x, gu),
        lo(vis.min.y, gv),
        hi(vis.max.x, gu),
        hi(vis.max.y, gv),
    ];
    let size = |uv: [f32; 4], k: f32| ((uv[2] - uv[0]) * pw * k, (uv[3] - uv[1]) * ph * k);
    let fits = |(w, h): (f32, f32)| {
        w <= cap.side as f32 && h <= cap.side as f32 && (w * h) as f64 <= cap.pixels as f64
    };
    // The margin if it fits, else the visible part alone; past the cap the
    // zoom is lowered to fit, still sharper than the PNG.
    let uv = if fits(size(wide, k)) {
        wide
    } else {
        [vis.min.x, vis.min.y, vis.max.x, vis.max.y]
    };
    let (w, h) = size(uv, k);
    let fit = ((cap.pixels as f32 / (w * h)).sqrt())
        .min(cap.side as f32 / w.max(h))
        .min(1.0);
    let (w, h) = ((w * fit).ceil() as u32, (h * fit).ceil() as u32);
    (w > 0 && h > 0).then_some(Plan {
        key: Key { bucket, uv },
        w: w.min(cap.side),
        h: h.min(cap.side),
    })
}

/// A drawn re-draw.
struct Tex {
    key: Key,
    tex: TextureHandle,
    pixels: u64,
    used: u64,
}

/// One picture's re-draws.
struct Sharp {
    svg: Arc<str>,
    /// Parsed once; `Err` when the SVG fails the checks.
    tree: Option<Result<Arc<SvgTree>, ()>>,
    textures: Vec<Tex>,
    /// The re-draw last asked for, and since when (seconds).
    wanted: Option<(Plan, f64)>,
    /// A re-draw being made on the worker thread.
    pending: Option<Key>,
}

/// A finished re-draw from the worker thread.
#[cfg(not(target_arch = "wasm32"))]
struct Done {
    layer: LayerId,
    svg: Arc<str>,
    plan: Plan,
    tree: Result<Arc<SvgTree>, ()>,
    pixels: Option<Vec<u8>>,
}

/// The sharp re-draws of the document's SVG pictures, by layer.
pub(crate) struct SharpCache {
    per: HashMap<LayerId, Sharp>,
    clock: u64,
    #[cfg(not(target_arch = "wasm32"))]
    done: (
        std::sync::mpsc::Sender<Done>,
        std::sync::mpsc::Receiver<Done>,
    ),
}

// Derivable on the web, which has no worker channel.
#[cfg_attr(target_arch = "wasm32", allow(clippy::derivable_impls))]
impl Default for SharpCache {
    fn default() -> Self {
        Self {
            per: HashMap::new(),
            clock: 0,
            #[cfg(not(target_arch = "wasm32"))]
            done: std::sync::mpsc::channel(),
        }
    }
}

impl Clone for SharpCache {
    /// A copy starts empty: textures are re-drawn on demand.
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for SharpCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharpCache")
            .field("pictures", &self.per.len())
            .finish()
    }
}

/// The part of texture `key` that shows `vis`, or `None` if it doesn't
/// cover it.
fn sub_uv(key: &Key, vis: Rect) -> Option<Rect> {
    let [u0, v0, u1, v1] = key.uv;
    let eps = 1e-6;
    if vis.min.x < u0 - eps || vis.min.y < v0 - eps || vis.max.x > u1 + eps || vis.max.y > v1 + eps
    {
        return None;
    }
    let (w, h) = (u1 - u0, v1 - v0);
    Some(Rect::from_min_max(
        pos2((vis.min.x - u0) / w, (vis.min.y - v0) / h),
        pos2((vis.max.x - u0) / w, (vis.max.y - v0) / h),
    ))
}

impl SharpCache {
    /// Forget pictures that are gone or whose SVG changed.
    pub(crate) fn retain(&mut self, keep: impl Fn(&LayerId, &Arc<str>) -> bool) {
        self.per.retain(|l, s| keep(l, &s.svg));
    }

    /// The sharp texture and its UVs for `layer`'s visible part `vis`, if
    /// one is ready; asks for a re-draw when the view has been still long
    /// enough. `None` draws the PNG.
    pub(crate) fn texture(
        &mut self,
        ctx: &egui::Context,
        layer: LayerId,
        img: &RefImage,
        vis: Rect,
        screen_px: (f32, f32),
    ) -> Option<(egui::TextureId, Rect)> {
        let svg = img.svg.as_ref()?;
        self.receive(ctx);
        let now = ctx.input(|i| i.time);
        self.clock += 1;
        let clock = self.clock;
        let cap = if cfg!(target_arch = "wasm32") {
            WEB_CAP
        } else {
            DESKTOP_CAP
        };
        let side = u32::try_from(ctx.input(|i| i.max_texture_side)).unwrap_or(u32::MAX);
        let cap = Cap {
            side: cap.side.min(side),
            ..cap
        };
        let s = self.per.entry(layer).or_insert_with(|| Sharp {
            svg: Arc::clone(svg),
            tree: None,
            textures: Vec::new(),
            wanted: None,
            pending: None,
        });
        if matches!(s.tree, Some(Err(()))) {
            return None;
        }
        let want = plan(img, vis, screen_px, cap);
        // Ask once the view has held still.
        if let Some(p) = want {
            let have = s.textures.iter().any(|t| t.key == p.key) || s.pending == Some(p.key);
            match s.wanted {
                Some((w, since)) if w.key == p.key => {
                    if !have && now - since >= IDLE_SECONDS {
                        self.start(ctx, layer, p);
                    } else if !have {
                        ctx.request_repaint_after(std::time::Duration::from_secs_f64(IDLE_SECONDS));
                    }
                }
                _ => {
                    s.wanted = Some((p, now));
                    if !have {
                        ctx.request_repaint_after(std::time::Duration::from_secs_f64(IDLE_SECONDS));
                    }
                }
            }
        }
        let s = self.per.get_mut(&layer)?;
        // The best texture that covers the view: the asked-for zoom, else
        // the nearest one, while the new one is drawn. None when the PNG is
        // as sharp as the screen.
        let target = want?.key.bucket;
        let best = s
            .textures
            .iter_mut()
            .filter_map(|t| sub_uv(&t.key, vis).map(|uv| (t, uv)))
            .min_by_key(|(t, _)| (t.key.bucket - target).abs())?;
        best.0.used = clock;
        Some((best.0.tex.id(), best.1))
    }

    /// Start re-drawing `plan` for `layer`.
    fn start(&mut self, ctx: &egui::Context, layer: LayerId, plan: Plan) {
        let Some(s) = self.per.get_mut(&layer) else {
            return;
        };
        let svg = Arc::clone(&s.svg);
        let tree = s.tree.clone();
        s.pending = Some(plan.key);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let tx = self.done.0.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let tree = tree.unwrap_or_else(|| sharp_source(&svg).map(Arc::new).map_err(|_| ()));
                let pixels = tree
                    .as_ref()
                    .ok()
                    .and_then(|t| draw_part(t, plan.key.uv, plan.w, plan.h));
                // The receiver is gone only when the app is closing.
                let _ = tx.send(Done {
                    layer,
                    svg,
                    plan,
                    tree,
                    pixels,
                });
                ctx.request_repaint();
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let tree = tree.unwrap_or_else(|| sharp_source(&svg).map(Arc::new).map_err(|_| ()));
            let pixels = tree
                .as_ref()
                .ok()
                .and_then(|t| draw_part(t, plan.key.uv, plan.w, plan.h));
            self.finish(ctx, layer, &svg, plan, tree, pixels);
        }
    }

    /// Take finished re-draws from the worker thread.
    fn receive(&mut self, ctx: &egui::Context) {
        #[cfg(not(target_arch = "wasm32"))]
        while let Ok(d) = self.done.1.try_recv() {
            self.finish(ctx, d.layer, &d.svg, d.plan, d.tree, d.pixels);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = ctx;
    }

    /// Keep a finished re-draw, within [`MAX_PER_IMAGE`] and
    /// [`MAX_TOTAL_PIXELS`].
    fn finish(
        &mut self,
        ctx: &egui::Context,
        layer: LayerId,
        svg: &Arc<str>,
        plan: Plan,
        tree: Result<Arc<SvgTree>, ()>,
        pixels: Option<Vec<u8>>,
    ) {
        self.clock += 1;
        let clock = self.clock;
        let Some(s) = self
            .per
            .get_mut(&layer)
            .filter(|s| Arc::ptr_eq(&s.svg, svg))
        else {
            return;
        };
        s.tree = Some(tree);
        if s.pending == Some(plan.key) {
            s.pending = None;
        }
        let Some(pixels) = pixels else {
            return;
        };
        let size = [plan.w as usize, plan.h as usize];
        if pixels.len() != size[0] * size[1] * 4 {
            return;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
        let tex = ctx.load_texture(
            format!("locus-sharp-{}", layer.get()),
            image,
            egui::TextureOptions::LINEAR,
        );
        s.textures.push(Tex {
            key: plan.key,
            tex,
            pixels: u64::from(plan.w) * u64::from(plan.h),
            used: clock,
        });
        if s.textures.len() > MAX_PER_IMAGE
            && let Some(i) = oldest(s.textures.iter().map(|t| t.used))
        {
            s.textures.remove(i);
        }
        self.trim();
    }

    /// Drop the least recently used textures past [`MAX_TOTAL_PIXELS`].
    fn trim(&mut self) {
        loop {
            let total: u64 = self
                .per
                .values()
                .flat_map(|s| &s.textures)
                .map(|t| t.pixels)
                .sum();
            if total <= MAX_TOTAL_PIXELS {
                return;
            }
            let Some((layer, i)) = self
                .per
                .iter()
                .flat_map(|(l, s)| {
                    s.textures
                        .iter()
                        .enumerate()
                        .map(move |(i, t)| (*l, i, t.used))
                })
                .min_by_key(|(_, _, used)| *used)
                .map(|(l, i, _)| (l, i))
            else {
                return;
            };
            if let Some(s) = self.per.get_mut(&layer) {
                s.textures.remove(i);
            }
        }
    }

    /// Sharp textures kept for `layer`, and in all (for tests).
    #[cfg(test)]
    pub(crate) fn kept(&self, layer: LayerId) -> (usize, u64) {
        (
            self.per.get(&layer).map_or(0, |s| s.textures.len()),
            self.per
                .values()
                .flat_map(|s| &s.textures)
                .map(|t| t.pixels)
                .sum(),
        )
    }
}

/// The index of the smallest `used`.
fn oldest(used: impl Iterator<Item = u64>) -> Option<usize> {
    used.enumerate().min_by_key(|(_, u)| *u).map(|(i, _)| i)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // fixtures built in the test
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use locus_geom::Vec2;

    const BADGE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80mm" height="50mm" viewBox="0 0 80 50">
        <rect x="2" y="2" width="76" height="46" rx="6" fill="#f70"/>
        <path d="M40 15 L70 15 L55 40 Z" fill="#0a6"/>
      </svg>"##;

    fn badge() -> RefImage {
        let (img, _) =
            locus_import::svg_picture::reference_image(BADGE.as_bytes(), Vec2::ZERO).unwrap();
        assert!(img.svg.is_some());
        img
    }

    fn all() -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
    }

    /// The PNG is drawn while it is as sharp as the screen; zoomed in, a
    /// re-draw is asked for in √2 steps, and a small zoom or pan asks for
    /// the same one.
    #[test]
    fn a_redraw_is_planned_only_when_zoomed_in() {
        let img = badge();
        let (w, h) = (img.width_px as f32, img.height_px as f32);
        assert_eq!(plan(&img, all(), (w, h), DESKTOP_CAP), None);
        assert_eq!(plan(&img, all(), (w * 0.5, h * 0.5), DESKTOP_CAP), None);
        // A tenth of it a side, shown at 3 screen pixels per PNG pixel.
        let part = Rect::from_min_max(pos2(0.3, 0.3), pos2(0.4, 0.4));
        let p = plan(&img, part, (w * 0.3, h * 0.3), DESKTOP_CAP).unwrap();
        assert_eq!(p.key.bucket, 4, "3x rounds up to 2^(4/2) = 4x");
        let nudged = Rect::from_min_max(pos2(0.305, 0.3), pos2(0.405, 0.4));
        let q = plan(&img, nudged, (w * 0.31, h * 0.31), DESKTOP_CAP).unwrap();
        assert_eq!(p.key, q.key, "a small pan and zoom reuse it");
        assert!(sub_uv(&p.key, part).is_some() && sub_uv(&p.key, nudged).is_some());
    }

    /// However far in, one re-draw stays within the cap (#682).
    #[test]
    fn a_redraw_never_passes_the_cap() {
        let img = badge();
        for cap in [DESKTOP_CAP, WEB_CAP] {
            for zoom in [2.0f32, 10.0, 1e3, 1e6, 1e9] {
                let side = 1.0 / zoom;
                let part = Rect::from_min_max(pos2(0.5, 0.5), pos2(0.5 + side, 0.5 + side));
                let Some(p) = plan(&img, part, (1456.0, 819.0), cap) else {
                    continue;
                };
                assert!(p.w <= cap.side && p.h <= cap.side, "{zoom}");
                assert!(
                    u64::from(p.w) * u64::from(p.h) <= cap.pixels + 2 * u64::from(cap.side),
                    "{zoom}"
                );
                assert!(sub_uv(&p.key, part).is_some(), "it covers the view");
            }
            let huge = (1.0e9, 1.0e9);
            if let Some(p) = plan(&img, all(), huge, cap) {
                assert!(p.w <= cap.side && p.h <= cap.side);
            }
        }
    }

    /// Frames until `f` gives a texture, the clock moving on.
    fn frames(
        ctx: &egui::Context,
        cache: &mut SharpCache,
        img: &RefImage,
        part: Rect,
        start: f64,
    ) -> Option<(egui::TextureId, Rect)> {
        let mut out = None;
        for i in 0..400 {
            let input = egui::RawInput {
                time: Some(start + f64::from(i) * 0.02),
                ..Default::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    out = cache.texture(ui.ctx(), LayerId::new(1), img, part, (1400.0, 800.0));
                })
                .cleared();
            if out.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        out
    }

    /// In real frames: zoomed in, a sharp texture arrives once the view is
    /// still; at most two are kept per picture.
    #[test]
    fn sharp_textures_arrive_and_are_bounded() {
        let ctx = egui::Context::default();
        let mut cache = SharpCache::default();
        let img = badge();
        let mut start = 0.0;
        for k in 1..=3 {
            let side = 0.4 / k as f32;
            let part = Rect::from_min_max(pos2(0.1, 0.1), pos2(0.1 + side, 0.1 + side));
            let got = frames(&ctx, &mut cache, &img, part, start);
            assert!(got.is_some(), "zoom {k}");
            start += 20.0;
        }
        let (kept, pixels) = cache.kept(LayerId::new(1));
        assert!(kept <= MAX_PER_IMAGE, "{kept}");
        assert!(pixels <= MAX_TOTAL_PIXELS);
        // The PNG is enough at its own size: no texture is asked for.
        let input = egui::RawInput {
            time: Some(start),
            ..Default::default()
        };
        let mut out = Some((egui::TextureId::default(), all()));
        let _ = ctx
            .run_ui(input, |ui| {
                out = cache.texture(ui.ctx(), LayerId::new(1), &img, all(), (10.0, 10.0));
            })
            .cleared();
        assert_eq!(out, None);
    }

    /// An SVG that fails the checks draws as its PNG, never a panic.
    #[test]
    fn a_hostile_svg_draws_its_png() {
        let ctx = egui::Context::default();
        let mut cache = SharpCache::default();
        let mut img = badge();
        img.svg = Some(Arc::from("<svg><use href=\"#a\" id=\"a\"/></svg>"));
        let part = Rect::from_min_max(pos2(0.1, 0.1), pos2(0.2, 0.2));
        let got = frames(&ctx, &mut cache, &img, part, 0.0);
        assert_eq!(got, None);
        assert_eq!(cache.kept(LayerId::new(1)).0, 0);
    }
}
