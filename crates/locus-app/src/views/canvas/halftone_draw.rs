// SPDX-License-Identifier: AGPL-3.0-or-later

//! Halftone fills on the canvas (#1043). The dots come from the function the
//! exports use ([`locus_export::halftone`]), are made again only when their
//! region or fill changes, and are cut into triangles in drawing units, so a
//! pan or a zoom only moves them to the screen.

use crate::state::AppState;
use crate::view::View;
use egui::{Color32, Mesh, Painter, Rect};
use locus_doc::gradient::Frame;
use locus_doc::halftone::Halftone;
use locus_geom::{Aabb, Vec2};
use locus_region::{Area, Loop, RegionKey};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

/// Curves are drawn within this of their true shape, screen points.
const SAG_PT: f64 = 0.2;

/// One dot as triangles, in drawing units.
struct DotMesh {
    bounds: Aabb,
    points: Vec<Vec2>,
    triangles: Vec<[u32; 3]>,
}

/// The dots of one region, with what they were made from.
pub(crate) struct RegionDots {
    area: Area,
    halftone: Halftone,
    frame: Frame,
    pub(crate) made: Result<Dots, TooManyDots>,
    /// The triangles, and the zoom step they are fine enough for.
    mesh: Mutex<Option<(i32, Arc<Vec<DotMesh>>)>>,
}

use locus_export::halftone::{Dots, TooManyDots};

/// A region's dots, and why they aren't drawn if the file has too many.
#[derive(Clone)]
pub(crate) struct ShownDots {
    pub(crate) dots: Arc<RegionDots>,
    pub(crate) refused: Option<TooManyDots>,
}

/// Every halftone on the canvas, by the piece's key.
pub(crate) struct Halftones {
    stamp: u64,
    preview: Option<(RegionKey, Halftone)>,
    pub(crate) by_key: BTreeMap<RegionKey, ShownDots>,
}

/// Loops as triangles (even-odd, so holes stay open): the space between each
/// pair of neighbouring corner heights, cut into trapezoids.
fn triangulate(loops: &[Vec<Vec2>]) -> (Vec<Vec2>, Vec<[u32; 3]>) {
    let mut points = Vec::new();
    let mut triangles = Vec::new();
    #[allow(clippy::cast_possible_truncation)]
    let index = |points: &Vec<Vec2>| points.len() as u32;
    // A lone convex loop is a fan.
    if let [one] = loops
        && convex(one)
    {
        points.extend_from_slice(one);
        for i in 1..index(&points).saturating_sub(1) {
            triangles.push([0, i, i + 1]);
        }
        return (points, triangles);
    }
    let edges: Vec<(Vec2, Vec2)> = loops
        .iter()
        .flat_map(|l| l.iter().zip(l.iter().cycle().skip(1)))
        .map(|(a, b)| if a.y <= b.y { (*a, *b) } else { (*b, *a) })
        .collect();
    let mut heights: Vec<f64> = edges.iter().flat_map(|e| [e.0.y, e.1.y]).collect();
    heights.sort_by(f64::total_cmp);
    heights.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    for band in heights.windows(2) {
        let (lo, hi) = (band[0], band[1]);
        let mid = f64::midpoint(lo, hi);
        let x = |e: &(Vec2, Vec2), y: f64| e.0.x + (e.1.x - e.0.x) * (y - e.0.y) / (e.1.y - e.0.y);
        let mut across: Vec<&(Vec2, Vec2)> = edges
            .iter()
            .filter(|e| e.0.y < mid && e.1.y > mid)
            .collect();
        across.sort_by(|a, b| x(a, mid).total_cmp(&x(b, mid)));
        for pair in across.as_chunks::<2>().0 {
            let n = index(&points);
            points.extend([
                Vec2::new(x(pair[0], lo), lo),
                Vec2::new(x(pair[1], lo), lo),
                Vec2::new(x(pair[1], hi), hi),
                Vec2::new(x(pair[0], hi), hi),
            ]);
            triangles.push([n, n + 1, n + 2]);
            triangles.push([n, n + 2, n + 3]);
        }
    }
    (points, triangles)
}

fn convex(pts: &[Vec2]) -> bool {
    let n = pts.len();
    let turn = |i: usize| (pts[(i + 1) % n] - pts[i]).cross(pts[(i + 2) % n] - pts[(i + 1) % n]);
    n >= 3 && ((0..n).all(|i| turn(i) >= -1e-12) || (0..n).all(|i| turn(i) <= 1e-12))
}

impl RegionDots {
    fn new(area: Area, halftone: Halftone, frame: Frame) -> Self {
        let made = locus_export::halftone::dots(&area, &halftone, &frame);
        Self {
            area,
            halftone,
            frame,
            made,
            mesh: Mutex::new(None),
        }
    }

    /// The triangles for a zoom of `pt_per_mm`: finer curves as it grows.
    fn mesh(&self, pt_per_mm: f64) -> Arc<Vec<DotMesh>> {
        #[allow(clippy::cast_possible_truncation)]
        let step = (pt_per_mm.max(1e-6).log2() / 2.0).ceil() as i32;
        let mut kept = self.mesh.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((s, mesh)) = &*kept
            && *s == step
        {
            return mesh.clone();
        }
        let sag = SAG_PT / 4_f64.powi(step);
        let mut out = Vec::new();
        if let Ok(dots) = &self.made {
            let mut from = 0;
            for &to in &dots.ends {
                let loops: Vec<Vec<Vec2>> = dots.loops[from..to]
                    .iter()
                    .map(|l: &Loop| {
                        let mut pts = l.flatten(sag);
                        pts.dedup_by(|a, b| a.distance(*b) < 1e-9);
                        pts
                    })
                    .collect();
                from = to;
                let (points, triangles) = triangulate(&loops);
                let Some(first) = points.first() else {
                    continue;
                };
                let bounds = points.iter().fold(Aabb::from_point(*first), |mut b, p| {
                    b = b.union(Aabb::from_point(*p));
                    b
                });
                out.push(DotMesh {
                    bounds,
                    points,
                    triangles,
                });
            }
        }
        let out = Arc::new(out);
        *kept = Some((step, out.clone()));
        out
    }

    /// Draw the dots that can be seen.
    pub(crate) fn draw(&self, painter: &Painter, view: &View, rect: Rect, colour: Color32) {
        let dots = self.mesh(view.pt_per_mm);
        let seen = Aabb::from_points(
            view.to_world(rect.left_top(), rect),
            view.to_world(rect.right_bottom(), rect),
        );
        let mut mesh = Mesh::default();
        for d in dots.iter() {
            if d.bounds.max.x < seen.min.x
                || d.bounds.min.x > seen.max.x
                || d.bounds.max.y < seen.min.y
                || d.bounds.min.y > seen.max.y
            {
                continue;
            }
            #[allow(clippy::cast_possible_truncation)]
            let base = mesh.vertices.len() as u32;
            for p in &d.points {
                mesh.colored_vertex(view.to_screen(*p, rect), colour);
            }
            for [a, b, c] in &d.triangles {
                mesh.add_triangle(base + a, base + b, base + c);
            }
        }
        painter.add(mesh);
    }
}

impl AppState {
    /// The dots of every halftone, kept until the drawing or a handle being
    /// dragged changes; a region whose outline and fill are as they were
    /// keeps its dots.
    pub(crate) fn halftones(&self, ctx: &egui::Context) -> Arc<Halftones> {
        let stamp = self.doc.scene_stamp;
        let preview = self.halftone_preview_now();
        let id = egui::Id::unique("locus.halftones");
        let kept: Option<Arc<Halftones>> = ctx.data(|d| d.get_temp(id));
        if let Some(k) = &kept
            && k.stamp == stamp
            && k.preview == preview
        {
            return k.clone();
        }
        let next = Arc::new(self.make_halftones(stamp, preview, kept.as_deref()));
        ctx.data_mut(|d| d.insert_temp(id, next.clone()));
        next
    }

    fn make_halftones(
        &self,
        stamp: u64,
        preview: Option<(RegionKey, Halftone)>,
        old: Option<&Halftones>,
    ) -> Halftones {
        let regions = self.regions();
        let fills = self.region_fills_of_regions();
        let areas = if fills
            .iter()
            .any(|f| f.as_ref().is_some_and(|f| f.halftone.is_some()))
        {
            locus_export::halftone::painted(
                self.doc.sketcher.document(),
                regions,
                fills,
                self.knocked_out_regions(),
                &self.doc.scene.replaced,
            )
        } else {
            Vec::new()
        };
        let made: Vec<(RegionKey, Arc<RegionDots>)> = areas
            .into_iter()
            .map(|a| {
                let key = self.piece_key(&regions[a.region].key);
                let (mut halftone, mut frame) = (a.halftone.clone(), a.frame);
                // While a handle is dragged, the fade it makes.
                if let Some((k, h)) = &preview
                    && *k == key
                {
                    halftone = h.clone();
                    let r = self
                        .piece_shape(&regions[a.region].key)
                        .unwrap_or(&regions[a.region]);
                    frame = locus_doc::gradient::region_frame_at(r, h.frame_angle, h.frame_flip)
                        .unwrap_or(frame);
                }
                let same = old.and_then(|o| o.by_key.get(&key)).filter(|s| {
                    s.dots.halftone == halftone && s.dots.frame == frame && s.dots.area == a.area
                });
                let dots = match same {
                    Some(s) => s.dots.clone(),
                    None => Arc::new(RegionDots::new(a.area, halftone, frame)),
                };
                (key, dots)
            })
            .collect();
        let counts: Vec<_> = made
            .iter()
            .map(|(_, d)| (d.made.as_ref().ok().map(|m| m.count), d.halftone.spacing))
            .collect();
        let limit = locus_export::halftone::file_limit(&counts);
        let by_key = made
            .into_iter()
            .zip(limit)
            .map(|((key, dots), refused)| {
                let refused = refused.or_else(|| dots.made.as_ref().err().copied());
                (key, ShownDots { dots, refused })
            })
            .collect();
        Halftones {
            stamp,
            preview,
            by_key,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area_of(points: &[Vec2], triangles: &[[u32; 3]]) -> f64 {
        triangles
            .iter()
            .map(|[a, b, c]| {
                let (a, b, c) = (
                    points[*a as usize],
                    points[*b as usize],
                    points[*c as usize],
                );
                (b - a).cross(c - a).abs() / 2.0
            })
            .sum()
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Vec<Vec2> {
        vec![
            Vec2::new(x, y),
            Vec2::new(x + w, y),
            Vec2::new(x + w, y + h),
            Vec2::new(x, y + h),
        ]
    }

    #[test]
    fn triangles_keep_holes_open_and_follow_dents() {
        let (p, t) = triangulate(&[rect(0.0, 0.0, 4.0, 4.0)]);
        assert_eq!(t.len(), 2);
        assert!((area_of(&p, &t) - 16.0).abs() < 1e-9);
        let mut hole = rect(1.0, 1.0, 2.0, 2.0);
        hole.reverse();
        let (p, t) = triangulate(&[rect(0.0, 0.0, 4.0, 4.0), hole]);
        assert!((area_of(&p, &t) - 12.0).abs() < 1e-9);
        // An L shape isn't convex.
        let l = vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(2.0, 0.0),
            Vec2::new(2.0, 1.0),
            Vec2::new(1.0, 1.0),
            Vec2::new(1.0, 2.0),
            Vec2::new(0.0, 2.0),
        ];
        assert!(!convex(&l));
        let (p, t) = triangulate(&[l]);
        assert!((area_of(&p, &t) - 3.0).abs() < 1e-9);
    }
}
