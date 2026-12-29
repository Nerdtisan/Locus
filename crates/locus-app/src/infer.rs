// SPDX-License-Identifier: AGPL-3.0-or-later
//! Auto-constraint inference while drawing (#69, SPEC §6.2), independent of
//! the GUI.
//!
//! Given what is under the cursor, propose the constraints the shape being
//! drawn should be created with, Fusion-style: coincident (snap onto an
//! existing point), point-on-curve, horizontal, vertical and tangent. The
//! result is a [`Pick`]: an adjusted position plus the hints that become
//! constraints in the same command as the shape (SPEC §11).

use crate::scene::{Handle, Item, Shape};
use crate::tools::{Host, LineHint, Pick, Tool};
use locus_doc::EntityId;
use locus_geom::{Cubic, SOLVER_TOL, Vec2};
use std::collections::BTreeSet;

/// A line within this angle of horizontal / vertical / tangent snaps to it.
pub const ANGLE_TOL_DEG: f64 = 4.0;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// The global auto-constrain toggle. Off still snaps onto points (that is
    /// sharing, not a constraint); everything else is suppressed. Holding the
    /// suppress modifier is the same as off for one click.
    pub enabled: bool,
    /// Snap distance in mm.
    pub tol: f64,
    /// Snap onto points and curves (Grid and snaps ▾ Snap to geometry,
    /// M5 design §2.4). Off, the cursor never lands on existing geometry.
    pub geometry: bool,
    /// With `geometry`: snap onto lines and curves too (on the curve, a
    /// midpoint, an intersection; View ▸ Snap to curves, #647), and line up
    /// on a line's extension. Off, only points and the origin snap.
    pub curves: bool,
    /// Snap free picks to this grid step in mm (Snap to grid). Geometry
    /// wins where both apply, as in Fusion.
    pub grid: Option<f64>,
}

/// `p` rounded to the nearest multiple of `step` (mm) on each axis.
fn on_grid(p: Vec2, step: Option<f64>) -> Vec2 {
    match step.filter(|s| *s > 0.0 && s.is_finite()) {
        Some(s) => Vec2::new((p.x / s).round() * s, (p.y / s).round() * s),
        None => p,
    }
}

/// The start of the line being drawn.
#[derive(Clone, Copy, Debug)]
pub struct Anchor {
    pub pos: Vec2,
    /// The existing point entity it is, if it snapped onto one.
    pub point: Option<EntityId>,
}

/// The items a pick may land on: all of them, less any a point drag leaves
/// out, and less Bézier control handles, which only Measure reads: a line
/// snapped to one would share the handle's point and reshape the curve when
/// moved (#1009). A view, so a drag copies nothing on each movement (#732).
#[derive(Clone, Copy)]
struct Snappable<'a> {
    items: &'a [Item],
    skip: Option<&'a BTreeSet<EntityId>>,
    handles: bool,
}

impl<'a> Snappable<'a> {
    fn iter(self) -> impl Iterator<Item = &'a Item> {
        self.items
            .iter()
            .filter(move |i| self.handles || i.handle != Some(Handle::Control))
            .filter(move |i| self.skip.is_none_or(|s| !s.contains(&i.id)))
    }
}

/// What the cursor at `cursor` designates for `tool`.
///
/// `anchor` is the line's start when a line is being drawn; `curve_snap` says
/// whether the point being placed may snap onto a curve (the radius click of
/// a circle, say, may not).
pub fn infer(
    items: &[Item],
    opts: Options,
    tool: Tool,
    anchor: Option<Anchor>,
    curve_snap: bool,
    cursor: Vec2,
) -> Pick {
    pick(
        Snappable {
            items,
            skip: None,
            handles: tool == Tool::Measure,
        },
        opts,
        tool,
        anchor,
        curve_snap,
        cursor,
    )
}

/// [`infer`] for a point drag (#647): as with the Select tool, onto anything
/// but `skip`.
pub fn infer_drag(items: &[Item], skip: &BTreeSet<EntityId>, opts: Options, cursor: Vec2) -> Pick {
    let items = Snappable {
        items,
        skip: Some(skip),
        handles: false,
    };
    pick(items, opts, Tool::Select, None, true, cursor)
}

fn pick(
    items: Snappable<'_>,
    opts: Options,
    tool: Tool,
    anchor: Option<Anchor>,
    curve_snap: bool,
    cursor: Vec2,
) -> Pick {
    let curve_snap = curve_snap && opts.curves;
    if opts.geometry
        && let Some((id, pos)) = crate::hit::pick_point(items.iter(), cursor, opts.tol)
    {
        let mut pick = Pick::at_point(pos, id);
        if tool == Tool::ArcTangent {
            pick.host = host(items, id);
        }
        return pick;
    }
    // The sketch origin is a snap point for every drawing tool (#335).
    if opts.geometry && cursor.length() <= opts.tol {
        return Pick::at_origin();
    }
    let gridded = on_grid(cursor, opts.grid);
    // Point snap beats grid snap (#646): zoomed in, half a grid step is wider
    // than the snap radius, so a click just outside a point's radius can be
    // rounded onto (or next to) it. Reuse the point rather than placing a
    // second one there, which would leave the two unjoined.
    // But only where no curve can be snapped onto under the cursor (#899):
    // §6.2's order is points, then curves, then the grid, and half a grid
    // step reaches far along a curve from its own end.
    let rounds = opts.geometry
        && gridded != cursor
        && !(opts.enabled && curve_snap && nearest_curve(items, cursor, opts.tol).is_some());
    if rounds && let Some((id, pos)) = crate::hit::pick_point(items.iter(), gridded, opts.tol) {
        let mut pick = Pick::at_point(pos, id);
        if tool == Tool::ArcTangent {
            pick.host = host(items, id);
        }
        return pick;
    }
    if rounds && gridded.length() <= opts.tol {
        return Pick::at_origin();
    }
    let mut pick = Pick::free(gridded);
    if !opts.enabled {
        return pick;
    }
    if opts.geometry
        && tool == Tool::Line
        && let Some(a) = anchor
        && let Some((pos, arc)) = tangent(items, a, cursor)
    {
        pick.pos = pos;
        pick.line = Some(LineHint::Tangent(arc));
        return pick;
    }
    // Snaps to existing geometry (#357), each creating its constraint:
    // an intersection (on both curves), a line's midpoint, and from the
    // line being drawn, the foot of a perpendicular or a tangent point.
    if opts.geometry && curve_snap {
        if let Some((a, b, pos)) = intersection(items, cursor, opts.tol) {
            pick.pos = pos;
            pick.on_curve = Some(a);
            pick.on_curve2 = Some(b);
            return pick;
        }
        if let Some((line, pos)) = midpoint(items, cursor, opts.tol) {
            pick.pos = pos;
            pick.midpoint_of = Some(line);
            return pick;
        }
    }
    if opts.geometry
        && curve_snap
        && tool == Tool::Line
        && let Some(a) = anchor
    {
        if let Some((line, pos)) = perpendicular_foot(items, a.pos, cursor, opts.tol) {
            pick.pos = pos;
            pick.on_curve = Some(line);
            pick.line = Some(LineHint::Perpendicular(line));
            return pick;
        }
        if let Some((curve, pos)) = tangent_point(items, a.pos, cursor, opts.tol) {
            pick.pos = pos;
            pick.on_curve = Some(curve);
            pick.line = Some(LineHint::TangentTo(curve));
            return pick;
        }
    }
    if opts.geometry
        && curve_snap
        && let Some((curve, pos)) = nearest_curve(items, cursor, opts.tol)
    {
        pick.pos = pos;
        pick.on_curve = Some(curve);
        return pick;
    }
    // Inference along an existing line: its extension (#357). It lines the
    // pick up and never ties it (SPEC §6.2, #859): the extension has no
    // length limit, so the tie would land on lines far away, and a later
    // drag would move them.
    if opts.geometry
        && curve_snap
        && let Some((pos, from)) = extension(items, cursor, opts.tol)
    {
        pick.pos = pos;
        pick.guide = Some((from, pos));
        return pick;
    }
    // Curve snap beats grid snap, as point snap does (#646, #647): zoomed in,
    // a cursor just outside the snap radius can be rounded onto a curve. It
    // would look joined without being joined, so put it on the curve.
    if opts.geometry
        && curve_snap
        && gridded != cursor
        && let Some((curve, pos)) = nearest_curve(items, gridded, opts.tol)
    {
        pick.pos = pos;
        pick.on_curve = Some(curve);
        return pick;
    }
    if tool == Tool::Line
        && let Some(a) = anchor
    {
        if let Some((pos, hint)) = axis(a.pos, gridded) {
            pick.pos = pos;
            pick.line = Some(hint);
        } else if opts.geometry
            && let Some((line, pos)) = parallel(items, a.pos, gridded)
        {
            // Parallel to an existing line (#357).
            pick.pos = pos;
            pick.line = Some(LineHint::Parallel(line));
        }
    }
    pick
}

/// The lines, circles and arcs among `items`, by id. Text outlines aren't
/// curves to snap onto (#473).
fn curves(items: Snappable<'_>) -> impl Iterator<Item = (EntityId, Shape)> + '_ {
    items
        .iter()
        .filter(|i| !i.text)
        .filter(|i| matches!(i.shape, Shape::Line(_) | Shape::Circle(_) | Shape::Arc(_)))
        .map(|i| (i.id, i.shape))
}

/// Whether anything of `item` can be within `tol` of `p`: its box says no
/// without the exact distance, which costs far more (a Bézier's is solved
/// for), and a drag asks on every movement (#732).
fn in_reach(item: &Item, p: Vec2, tol: f64) -> bool {
    item.bbox.contains(p, tol + SOLVER_TOL)
}

/// [`curves`] that can be within `tol` of `p`.
fn curves_near(
    items: Snappable<'_>,
    p: Vec2,
    tol: f64,
) -> impl Iterator<Item = (EntityId, Shape)> + '_ {
    items
        .iter()
        .filter(move |i| in_reach(i, p, tol))
        .filter(|i| !i.text)
        .filter(|i| matches!(i.shape, Shape::Line(_) | Shape::Circle(_) | Shape::Arc(_)))
        .map(|i| (i.id, i.shape))
}

/// The intersection of two curves nearest `p`, within `tol` (#357).
fn intersection(items: Snappable<'_>, p: Vec2, tol: f64) -> Option<(EntityId, EntityId, Vec2)> {
    // Only curves passing near the cursor can meet there.
    let near: Vec<(EntityId, Shape)> = curves_near(items, p, tol).collect();
    let mut best: Option<(f64, EntityId, EntityId, Vec2)> = None;
    for (i, (ia, a)) in near.iter().enumerate() {
        for (ib, b) in near.iter().skip(i + 1) {
            if ia == ib {
                continue;
            }
            let pts: Vec<Vec2> = match (a, b) {
                (Shape::Line(x), Shape::Line(y)) => x.intersect_line(y).into_iter().collect(),
                (Shape::Line(x), Shape::Circle(c)) | (Shape::Circle(c), Shape::Line(x)) => {
                    x.intersect_circle(c)
                }
                (Shape::Line(x), Shape::Arc(c)) | (Shape::Arc(c), Shape::Line(x)) => {
                    x.intersect_arc(c)
                }
                (Shape::Circle(x), Shape::Circle(y)) => x.intersect_circle(y),
                (Shape::Circle(x), Shape::Arc(y)) | (Shape::Arc(y), Shape::Circle(x)) => {
                    x.intersect_arc(y)
                }
                (Shape::Arc(x), Shape::Arc(y)) => x.intersect_arc(y),
                _ => Vec::new(),
            };
            for q in pts {
                let d = q.distance(p);
                if d <= tol && best.is_none_or(|(bd, ..)| d < bd) {
                    best = Some((d, *ia, *ib, q));
                }
            }
        }
    }
    // Béziers too, against the others: a click where one crosses a line
    // still ties to the line (#1000). Only the few nearest of each, so a
    // dense trace costs a pointer move no more than a sparse drawing. Two
    // that share an end meet there, which the end snap has.
    let beziers = few_nearest(items, p, tol, |s| matches!(s, Shape::Cubic(_)));
    if !beziers.is_empty() {
        let others = few_nearest(items, p, tol, |s| {
            matches!(s, Shape::Line(_) | Shape::Circle(_) | Shape::Arc(_))
        });
        for a in &others {
            for b in &beziers {
                let shared = a
                    .ends
                    .zip(b.ends)
                    .is_some_and(|((s, e), (t, f))| s == t || s == f || e == t || e == f);
                let Shape::Cubic(c) = b.shape else { continue };
                if shared {
                    continue;
                }
                for q in crossings(&c, a.shape) {
                    let d = q.distance(p);
                    if d <= tol && best.is_none_or(|(bd, ..)| d < bd) {
                        best = Some((d, a.id, b.id, q));
                    }
                }
            }
        }
    }
    best.map(|(_, a, b, q)| (a, b, q))
}

/// How many curves of a kind a Bézier crossing is looked for among.
const FEW: usize = 6;

/// The nearest [`FEW`] curves of a kind passing within `tol` of `p`.
fn few_nearest<'a>(
    items: Snappable<'a>,
    p: Vec2,
    tol: f64,
    kind: impl Fn(Shape) -> bool,
) -> Vec<&'a Item> {
    let mut near: Vec<(f64, &Item)> = items
        .iter()
        .filter(|i| !i.text && kind(i.shape) && in_reach(i, p, tol))
        .filter_map(|i| Some((nearest_on(i.shape, p)?.distance(p), i)))
        .filter(|(d, _)| *d <= tol)
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
    near.into_iter().take(FEW).map(|(_, i)| i).collect()
}

/// Where Bézier `c` crosses a line, circle or arc: where it changes side,
/// halved down on. A touch that doesn't cross isn't one.
fn crossings(c: &Cubic, other: Shape) -> Vec<Vec2> {
    let side = |q: Vec2| match other {
        Shape::Line(l) => (l.b - l.a).cross(q - l.a),
        Shape::Circle(o) => q.distance(o.center) - o.radius,
        Shape::Arc(o) => q.distance(o.center) - o.radius(),
        Shape::Cubic(_) | Shape::Point(_) => 0.0,
    };
    const STEPS: u32 = 32;
    let mut out = Vec::new();
    let mut from = (0.0, side(c.eval(0.0)));
    for k in 1..=STEPS {
        let t = f64::from(k) / f64::from(STEPS);
        let to = (t, side(c.eval(t)));
        if (from.1 < 0.0) != (to.1 < 0.0) {
            let (mut lo, mut hi) = (from.0, to.0);
            for _ in 0..40 {
                let mid = 0.5 * (lo + hi);
                if (side(c.eval(mid)) < 0.0) == (from.1 < 0.0) {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            // On the segment or arc itself, not where its carrier runs on.
            let q = c.eval(lo);
            if nearest_on(other, q).is_some_and(|n| n.distance(q) <= SOLVER_TOL) {
                out.push(q);
            }
        }
        from = to;
    }
    out
}

fn nearest_on(s: Shape, p: Vec2) -> Option<Vec2> {
    Some(match s {
        Shape::Point(_) => return None,
        Shape::Line(l) => l.closest_point(p),
        Shape::Arc(a) => a.closest_point(p),
        Shape::Cubic(c) => c.closest_point(p),
        Shape::Circle(c) => c.center + (p - c.center).normalized(1e-12)? * c.radius,
    })
}

/// A line's midpoint within `tol` of `p` (#357).
fn midpoint(items: Snappable<'_>, p: Vec2, tol: f64) -> Option<(EntityId, Vec2)> {
    curves_near(items, p, tol)
        .filter_map(|(id, s)| match s {
            Shape::Line(l) => Some((id, l.eval(0.5))),
            _ => None,
        })
        .filter(|(_, m)| m.distance(p) <= tol)
        .min_by(|a, b| a.1.distance(p).total_cmp(&b.1.distance(p)))
}

/// The foot of the perpendicular from `from` onto a line, near `p`.
fn perpendicular_foot(
    items: Snappable<'_>,
    from: Vec2,
    p: Vec2,
    tol: f64,
) -> Option<(EntityId, Vec2)> {
    curves(items)
        .filter_map(|(id, s)| {
            let Shape::Line(l) = s else { return None };
            let u = (l.b - l.a).normalized(1e-12)?;
            let foot = l.a + u * (from - l.a).dot(u);
            // Not from a point on the line itself, and on the segment.
            let on = (foot - l.a).dot(u) >= -tol && (foot - l.a).dot(u) <= l.length() + tol;
            (from.distance(foot) > tol && on && foot.distance(p) <= tol).then_some((id, foot))
        })
        .min_by(|a, b| a.1.distance(p).total_cmp(&b.1.distance(p)))
}

/// Where a line from `from` touches a circle or arc tangentially, near `p`.
fn tangent_point(items: Snappable<'_>, from: Vec2, p: Vec2, tol: f64) -> Option<(EntityId, Vec2)> {
    let mut best: Option<(f64, EntityId, Vec2)> = None;
    for (id, s) in curves(items) {
        let (c, r, arc) = match s {
            Shape::Circle(c) => (c.center, c.radius, None),
            Shape::Arc(a) => (a.center, a.radius(), Some(a)),
            _ => continue,
        };
        let d = from.distance(c);
        if d <= r + tol {
            continue;
        }
        let Some(u) = (from - c).normalized(1e-12) else {
            continue;
        };
        let t = (r / d).acos();
        for q in [c + u.rotated(t) * r, c + u.rotated(-t) * r] {
            if arc.is_some_and(|a| !a.contains_point_angle(q)) {
                continue;
            }
            let dist = q.distance(p);
            if dist <= tol && best.is_none_or(|(bd, ..)| dist < bd) {
                best = Some((dist, id, q));
            }
        }
    }
    best.map(|(_, id, q)| (id, q))
}

/// A point on a line's extension beyond its ends near `p` (#357): the
/// point, and the end the dashed guide starts from.
fn extension(items: Snappable<'_>, p: Vec2, tol: f64) -> Option<(Vec2, Vec2)> {
    curves(items)
        .filter_map(|(_, s)| {
            let Shape::Line(l) = s else { return None };
            let len = l.length();
            let u = (l.b - l.a).normalized(1e-12)?;
            let t = (p - l.a).dot(u);
            let q = l.a + u * t;
            let beyond = t < -tol || t > len + tol;
            let from = if t < 0.0 { l.a } else { l.b };
            (beyond && q.distance(p) <= tol).then_some((q, from))
        })
        .min_by(|a, b| a.0.distance(p).total_cmp(&b.0.distance(p)))
}

/// From `from` towards `to`, parallel to an existing line if close in
/// angle (#357): the point projected onto that direction.
fn parallel(items: Snappable<'_>, from: Vec2, to: Vec2) -> Option<(EntityId, Vec2)> {
    let d = to - from;
    if d.length() < 1e-9 {
        return None;
    }
    let tol = ANGLE_TOL_DEG.to_radians().sin();
    curves(items)
        .filter_map(|(id, s)| {
            let Shape::Line(l) = s else { return None };
            let u = (l.b - l.a).normalized(1e-12)?;
            let sin = (u.cross(d) / d.length()).abs();
            (sin < tol).then(|| (sin, id, from + u * d.dot(u)))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id, q)| (id, q))
}

/// The curve nearest `p` within `tol`, and the closest point on it. Lines and
/// arcs and circles; points are handled before this.
fn nearest_curve(items: Snappable<'_>, p: Vec2, tol: f64) -> Option<(EntityId, Vec2)> {
    let mut best: Option<(f64, EntityId, Vec2)> = None;
    for item in items.iter().filter(|i| !i.text && in_reach(i, p, tol)) {
        let Some(q) = nearest_on(item.shape, p) else {
            continue;
        };
        let d = p.distance(q);
        if d <= tol && best.is_none_or(|(bd, bid, _)| d < bd || (d == bd && item.id < bid)) {
            best = Some((d, item.id, q));
        }
    }
    best.map(|(_, id, q)| (id, q))
}

/// Horizontal or vertical from `from` to `to`, if close enough in angle.
fn axis(from: Vec2, to: Vec2) -> Option<(Vec2, LineHint)> {
    let d = to - from;
    let len = d.length();
    if len < 1e-9 {
        return None;
    }
    let tol = ANGLE_TOL_DEG.to_radians().sin();
    if (d.y / len).abs() < tol {
        Some((Vec2::new(to.x, from.y), LineHint::Horizontal))
    } else if (d.x / len).abs() < tol {
        Some((Vec2::new(from.x, to.y), LineHint::Vertical))
    } else {
        None
    }
}

/// The line, arc or Bézier that ends at `point`, and the direction it
/// continues in beyond that end (for a tangent arc, #156).
fn host(items: Snappable<'_>, point: EntityId) -> Option<Host> {
    items.iter().find_map(|item| {
        let (s, e) = item.ends?;
        if point != s && point != e {
            return None;
        }
        let at_end = point == e;
        let forward = match item.shape {
            Shape::Line(l) => l.b - l.a,
            Shape::Arc(a) => a.tangent(if at_end { 1.0 } else { 0.0 })?,
            Shape::Cubic(c) => {
                if at_end {
                    c.end_tangent()?
                } else {
                    c.start_tangent()?
                }
            }
            _ => return None,
        };
        // Line and Bézier-start tangents point along the curve's travel; the
        // continuation beyond the start is the opposite way.
        let dir = match item.shape {
            Shape::Cubic(c) if !at_end => -c.start_tangent()?,
            _ if at_end => forward,
            _ => -forward,
        };
        Some(Host {
            curve: Some(item.id),
            dir: dir.normalized(1e-12)?,
        })
    })
}

/// A line leaving an arc's end point along the arc's tangent (either way).
fn tangent(items: Snappable<'_>, anchor: Anchor, to: Vec2) -> Option<(Vec2, EntityId)> {
    let point = anchor.point?;
    let d = to - anchor.pos;
    let len = d.length();
    if len < 1e-9 {
        return None;
    }
    let tol = ANGLE_TOL_DEG.to_radians().sin();
    items.iter().find_map(|item| {
        let Shape::Arc(arc) = item.shape else {
            return None;
        };
        let (s, e) = item.ends?;
        if point != s && point != e {
            return None;
        }
        let t = (anchor.pos - arc.center).perp().normalized(1e-12)?;
        if (d.cross(t) / len).abs() >= tol {
            return None;
        }
        // Project onto the tangent line, keeping the side the cursor is on.
        Some((anchor.pos + t * d.dot(t), item.id))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use locus_geom::{Arc, Circle, Line};

    fn v(x: f64, y: f64) -> Vec2 {
        Vec2::new(x, y)
    }

    fn item(id: u64, shape: Shape) -> Item {
        Item {
            id: EntityId::new(id),
            bbox: shape.bbox(),
            shape,
            construction: false,
            locked: false,
            constrained: false,
            owned_point: false,
            derived_point: false,
            centre_of: None,
            asleep: false,
            ends: None,
            text: false,
            handle: None,
        }
    }

    const ON: Options = Options {
        enabled: true,
        tol: 1.0,
        geometry: true,
        curves: true,
        grid: None,
    };

    /// #335: near (0, 0) the pick is the origin; an existing point there
    /// wins (it is the origin once fixed); Snap to geometry off ignores it.
    #[test]
    fn the_origin_is_a_snap_point() {
        let p = infer(&[], ON, Tool::Line, None, true, v(0.4, -0.3));
        assert!(p.origin && p.pos == v(0.0, 0.0) && p.point.is_none());
        let far = infer(&[], ON, Tool::Line, None, true, v(3.0, 0.0));
        assert!(!far.origin);
        let items = [item(9, Shape::Point(v(0.0, 0.0)))];
        let p = infer(&items, ON, Tool::Line, None, true, v(0.2, 0.2));
        assert_eq!(p.point, Some(EntityId::new(9)));
        assert!(!p.origin);
        let off = Options {
            geometry: false,
            ..ON
        };
        assert!(!infer(&[], off, Tool::Line, None, true, v(0.2, 0.2)).origin);
    }

    /// #646: a click outside the snap radius that the grid rounds onto a
    /// point (or the origin) designates that point, not a new one there.
    #[test]
    fn grid_rounding_onto_a_point_reuses_it() {
        let opts = Options {
            tol: 0.01,
            grid: Some(0.1),
            ..ON
        };
        let items = [item(9, Shape::Point(v(1.0, 0.5)))];
        let p = infer(&items, opts, Tool::Bezier, None, true, v(1.03, 0.52));
        assert_eq!(p.point, Some(EntityId::new(9)));
        let p = infer(&[], opts, Tool::Bezier, None, true, v(0.03, -0.02));
        assert!(p.origin);
        // Rounded onto an empty grid spot: a free point, as before.
        let p = infer(&items, opts, Tool::Bezier, None, true, v(1.33, 0.52));
        assert_eq!((p.point, p.origin), (None, false));
        // Snap to geometry off: the grid alone.
        let off = Options {
            geometry: false,
            ..opts
        };
        let p = infer(&items, off, Tool::Bezier, None, true, v(1.03, 0.52));
        assert_eq!(p.point, None);
    }

    /// #899: a click on a line or arc, under half a grid step from its end,
    /// stays where it was clicked; the grid rounding it onto the end doesn't
    /// make it the end (§6.2: points, then curves, then the grid).
    #[test]
    fn a_click_on_a_curve_is_not_rounded_onto_its_end() {
        // Screen points per mm, both with a grid step drawn 79 points wide.
        for ppm in [0.79, 7.9] {
            let step = crate::grid::minor_step(ppm).0;
            let opts = Options {
                tol: 6.0 / ppm,
                grid: Some(step),
                ..ON
            };
            // The shared end, on a grid point clear of the origin.
            let end = v(10.0 * step, 5.0 * step);
            let r = 20.0 * step;
            let centre = end - v(r, 0.0);
            let line = [
                line_item(1, end, end + v(5.0 * step, 0.0)),
                item(2, Shape::Point(end)),
            ];
            let arc = [
                item(
                    3,
                    Shape::Arc(Arc {
                        center: centre,
                        start: end,
                        end: centre + v(0.0, r),
                    }),
                ),
                item(2, Shape::Point(end)),
            ];
            for pt in [9.0, 18.0, 36.0] {
                let turn = pt / ppm / r;
                for (items, id, at) in [
                    (&line, 1, end + v(pt / ppm, 0.0)),
                    (&arc, 3, centre + v(turn.cos(), turn.sin()) * r),
                ] {
                    for tool in [Tool::Line, Tool::Select] {
                        let p = infer(items, opts, tool, None, true, at);
                        assert_eq!(
                            (p.on_curve, p.point),
                            (Some(EntityId::new(id)), None),
                            "{pt} pt along curve {id} at {ppm}"
                        );
                        assert!(p.pos.distance(at) < 1e-9, "{:?} {at:?}", p.pos);
                    }
                    // Where no curve can be snapped onto, the grid rounds as
                    // before, and the point there is reused (#646).
                    for off in [
                        Options {
                            curves: false,
                            ..opts
                        },
                        Options {
                            enabled: false,
                            ..opts
                        },
                    ] {
                        let p = infer(items, off, Tool::Line, None, true, at);
                        assert_eq!(p.point, Some(EntityId::new(2)));
                    }
                    // A circle's radius click never snaps to curves.
                    let p = infer(items, opts, Tool::Circle, None, false, at);
                    assert_eq!(p.point, Some(EntityId::new(2)));
                }
                // Beyond the end, off both curves: still the end point.
                for items in [&line, &arc] {
                    let at = end - v(pt / ppm, pt / ppm / 4.0);
                    let p = infer(items, opts, Tool::Line, None, true, at);
                    assert_eq!(p.point, Some(EntityId::new(2)), "beyond, {pt} pt");
                }
            }
        }
    }

    /// #647: Snap to curves off leaves points snapping but not lines.
    #[test]
    fn snap_to_curves_off_keeps_point_snaps_only() {
        let items = [
            item(1, Shape::Line(Line::new(v(0.0, 0.0), v(20.0, 0.0)))),
            item(2, Shape::Point(v(20.0, 0.0))),
        ];
        let on = infer(&items, ON, Tool::Select, None, true, v(7.0, 0.4));
        assert_eq!(on.on_curve, Some(EntityId::new(1)));
        let off = Options {
            curves: false,
            ..ON
        };
        let p = infer(&items, off, Tool::Select, None, true, v(7.0, 0.4));
        assert_eq!((p.on_curve, p.pos), (None, v(7.0, 0.4)));
        let p = infer(&items, off, Tool::Select, None, true, v(19.8, 0.3));
        assert_eq!(p.point, Some(EntityId::new(2)));
    }

    /// #647: a cursor outside the snap radius that the grid rounds onto a
    /// curve lands on that curve (and joins it), not merely next to it.
    #[test]
    fn grid_rounding_onto_a_curve_snaps_to_it() {
        let opts = Options {
            tol: 0.01,
            grid: Some(0.1),
            ..ON
        };
        let items = [line_item(4, v(0.0, 0.5), v(10.0, 0.5))];
        let p = infer(&items, opts, Tool::Select, None, true, v(3.03, 0.52));
        assert_eq!(p.on_curve, Some(EntityId::new(4)));
        assert!(p.pos.distance(v(3.0, 0.5)) < 1e-9, "{:?}", p.pos);
        // Rounded onto an empty grid spot: free, as before.
        let p = infer(&items, opts, Tool::Select, None, true, v(3.03, 0.57));
        assert_eq!(p.on_curve, None);
        // Snap to curves off: the grid alone.
        let off = Options {
            curves: false,
            ..opts
        };
        let p = infer(&items, off, Tool::Select, None, true, v(3.03, 0.52));
        assert_eq!(p.on_curve, None);
    }

    fn line_item(id: u64, a: Vec2, b: Vec2) -> Item {
        item(id, Shape::Line(Line::new(a, b)))
    }

    /// Regression (#473): a text's outline and path guide draw as line
    /// segments carrying the text's id. Snapping onto them (on, at a
    /// crossing, a midpoint or an extension) designated "a point on the
    /// text", which the Text tool's click couldn't place. They never snap.
    #[test]
    fn text_outlines_are_not_snapped_onto() {
        let text = |a, b| Item {
            text: true,
            handle: None,
            ..line_item(7, a, b)
        };
        let items = [
            text(v(-10.0, 0.0), v(10.0, 0.0)),
            text(v(3.0, -10.0), v(3.0, 10.0)),
        ];
        for at in [v(3.4, 0.3), v(-5.0, 0.4), v(0.3, 0.2), v(25.0, 0.6)] {
            let p = infer(&items, ON, Tool::Text, None, true, at);
            assert_eq!(
                (p.on_curve, p.on_curve2, p.midpoint_of),
                (None, None, None),
                "{at:?}"
            );
            assert_eq!(p.guide, None);
        }
    }

    /// #357: each snap to existing geometry, and what it designates.
    #[test]
    fn snaps_to_existing_geometry() {
        // Two crossing lines: the crossing.
        let items = [
            line_item(1, v(-10.0, 0.0), v(10.0, 0.0)),
            line_item(2, v(3.0, -10.0), v(3.0, 10.0)),
        ];
        let p = infer(&items, ON, Tool::Point, None, true, v(3.4, 0.3));
        assert_eq!(
            (p.on_curve, p.on_curve2),
            (Some(EntityId::new(1)), Some(EntityId::new(2)))
        );
        assert!(p.pos.distance(v(3.0, 0.0)) < 1e-9);
        // A line's midpoint.
        let items = [line_item(1, v(0.0, 0.0), v(20.0, 0.0))];
        let p = infer(&items, ON, Tool::Point, None, true, v(10.3, 0.4));
        assert_eq!(p.midpoint_of, Some(EntityId::new(1)));
        assert!(p.pos.distance(v(10.0, 0.0)) < 1e-9);
        // Perpendicular foot from the line being drawn.
        let items = [line_item(1, v(0.0, 0.0), v(20.0, 20.0))];
        let p = infer(&items, ON, Tool::Line, anchor(0.0, 10.0), true, v(5.4, 4.6));
        assert_eq!(p.line, Some(LineHint::Perpendicular(EntityId::new(1))));
        assert!(p.pos.distance(v(5.0, 5.0)) < 1e-9);
        // Tangent point on a circle.
        let items = [item(1, Shape::Circle(Circle::new(v(0.0, 0.0), 5.0)))];
        let t = (5.0f64 / 10.0).acos();
        let touch = v(0.0, 0.0) + v(1.0, 0.0).rotated(t) * 5.0;
        let p = infer(
            &items,
            ON,
            Tool::Line,
            anchor(10.0, 0.0),
            true,
            touch + v(0.3, 0.2),
        );
        assert_eq!(p.line, Some(LineHint::TangentTo(EntityId::new(1))));
        assert!(p.pos.distance(touch) < 1e-9);
        // Along a line's extension, with a guide from its end, and no tie
        // to the line (#859), with Snap to grid on or off.
        let items = [line_item(1, v(0.0, 0.0), v(10.0, 0.0))];
        for grid in [None, Some(10.0)] {
            let opts = Options { grid, ..ON };
            let p = infer(&items, opts, Tool::Point, None, true, v(25.0, 0.6));
            assert_eq!((p.on_curve, p.point), (None, None), "{grid:?}");
            assert_eq!(p.guide, Some((v(10.0, 0.0), v(25.0, 0.0))));
            assert_eq!(p.pos, v(25.0, 0.0), "lined up, not rounded");
        }
        // Parallel to an existing diagonal.
        let items = [line_item(1, v(0.0, 0.0), v(10.0, 10.0))];
        let p = infer(
            &items,
            ON,
            Tool::Line,
            anchor(20.0, 0.0),
            true,
            v(30.2, 9.9),
        );
        assert_eq!(p.line, Some(LineHint::Parallel(EntityId::new(1))));
        let d = p.pos - v(20.0, 0.0);
        assert!((d.x - d.y).abs() < 1e-9);
    }

    /// Snap to grid rounds free picks to the step; geometry still wins,
    /// and Snap to geometry off ignores points (#328, design §2.4).
    #[test]
    fn grid_and_geometry_snaps() {
        let grid = Options {
            grid: Some(5.0),
            ..ON
        };
        let p = infer(&[], grid, Tool::Point, None, true, v(7.4, -3.0));
        assert_eq!(p.pos, v(5.0, -5.0));
        let items = [item(7, Shape::Point(v(7.0, 0.0)))];
        let p = infer(&items, grid, Tool::Point, None, true, v(7.4, 0.3));
        assert_eq!(p.point, Some(EntityId::new(7)));
        let no_geo = Options {
            geometry: false,
            ..ON
        };
        let p = infer(&items, no_geo, Tool::Point, None, true, v(7.4, 0.3));
        assert_eq!(p.point, None);
        assert_eq!(p.pos, v(7.4, 0.3));
    }

    fn anchor(x: f64, y: f64) -> Option<Anchor> {
        Some(Anchor {
            pos: v(x, y),
            point: None,
        })
    }

    #[test]
    fn near_horizontal_and_vertical_snap_and_say_so() {
        let p = infer(&[], ON, Tool::Line, anchor(0.0, 0.0), true, v(10.0, 0.4));
        assert_eq!(p.line, Some(LineHint::Horizontal));
        assert_eq!(p.pos, v(10.0, 0.0));
        let p = infer(&[], ON, Tool::Line, anchor(0.0, 0.0), true, v(-0.3, 10.0));
        assert_eq!(p.line, Some(LineHint::Vertical));
        assert_eq!(p.pos, v(0.0, 10.0));
    }

    #[test]
    fn a_clearly_diagonal_line_gets_no_hint() {
        let p = infer(&[], ON, Tool::Line, anchor(0.0, 0.0), true, v(10.0, 5.0));
        assert_eq!(p.line, None);
        assert_eq!(p.pos, v(10.0, 5.0));
    }

    #[test]
    fn the_toggle_suppresses_everything_but_point_sharing() {
        let off = Options {
            enabled: false,
            ..ON
        };
        let items = [item(7, Shape::Point(v(10.0, 0.2)))];
        let p = infer(
            &items,
            off,
            Tool::Line,
            anchor(0.0, 0.0),
            true,
            v(10.0, 0.4),
        );
        assert_eq!(p.point, Some(EntityId::new(7)));
        let p = infer(&[], off, Tool::Line, anchor(0.0, 0.0), true, v(10.0, 0.4));
        assert_eq!((p.line, p.on_curve, p.pos), (None, None, v(10.0, 0.4)));
    }

    #[test]
    fn existing_points_beat_curves_and_axis_hints() {
        let items = [
            item(1, Shape::Line(Line::new(v(0.0, 0.0), v(20.0, 0.0)))),
            item(2, Shape::Point(v(10.0, 0.3))),
        ];
        let p = infer(&items, ON, Tool::Line, anchor(0.0, 5.0), true, v(10.0, 0.0));
        assert_eq!(p.point, Some(EntityId::new(2)));
        assert_eq!(p.pos, v(10.0, 0.3));
        assert_eq!((p.on_curve, p.line), (None, None));
    }

    #[test]
    fn a_point_near_a_curve_lands_on_it() {
        let items = [
            item(1, Shape::Line(Line::new(v(0.0, 0.0), v(20.0, 0.0)))),
            item(3, Shape::Circle(Circle::new(v(0.0, 30.0), 5.0))),
        ];
        let p = infer(&items, ON, Tool::Point, None, true, v(8.0, 0.6));
        assert_eq!((p.on_curve, p.pos), (Some(EntityId::new(1)), v(8.0, 0.0)));
        let p = infer(&items, ON, Tool::Point, None, true, v(0.0, 35.4));
        assert_eq!(p.on_curve, Some(EntityId::new(3)));
        assert!((p.pos.distance(v(0.0, 30.0)) - 5.0).abs() < 1e-9);
        // …unless the tool says this click may not.
        let p = infer(&items, ON, Tool::Point, None, false, v(8.0, 0.6));
        assert_eq!(p.on_curve, None);
    }

    #[test]
    fn a_line_from_an_arc_end_snaps_to_the_tangent() {
        // Quarter arc about the origin, end point (0, 10) with id 12.
        let mut arc = item(
            10,
            Shape::Arc(Arc::new(v(0.0, 0.0), v(10.0, 0.0), v(0.0, 10.0))),
        );
        arc.ends = Some((EntityId::new(11), EntityId::new(12)));
        let a = Some(Anchor {
            pos: v(0.0, 10.0),
            point: Some(EntityId::new(12)),
        });
        // The tangent at (0, 10) is horizontal; leave to the left, a bit off.
        let items = [arc];
        let p = infer(&items, ON, Tool::Line, a, false, v(-20.0, 10.8));
        assert_eq!(p.line, Some(LineHint::Tangent(EntityId::new(10))));
        assert!((p.pos.y - 10.0).abs() < 1e-9 && (p.pos.x + 20.0).abs() < 0.1);
        // Not tangent: no hint from the arc.
        let p = infer(&items, ON, Tool::Line, a, false, v(-20.0, 25.0));
        assert_eq!(p.line, None);
        // A line from some other point is never tangent to it.
        let other = Some(Anchor {
            pos: v(0.0, 10.0),
            point: Some(EntityId::new(99)),
        });
        let p = infer(&items, ON, Tool::Line, other, false, v(-20.0, 10.8));
        assert_ne!(p.line, Some(LineHint::Tangent(EntityId::new(10))));
    }

    #[test]
    fn only_lines_get_line_hints() {
        let p = infer(&[], ON, Tool::Circle, anchor(0.0, 0.0), false, v(10.0, 0.2));
        assert_eq!(p.line, None);
    }

    /// A drag's snap copies nothing and skips what is out of reach (#732):
    /// neither may change a pick. The reference is a copy without the skipped
    /// items and with boxes that reach everywhere, so every exact distance is
    /// worked out, as before.
    #[test]
    fn leaving_out_far_curves_never_changes_a_pick() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % 10_000) as f64 / 10_000.0
        };
        let everywhere = locus_geom::Aabb::from_points(v(-1e9, -1e9), v(1e9, 1e9));
        let mut snapped = [0_usize; 6];
        for _ in 0..200 {
            // Whole and half millimetres, so points, ends and crossings
            // coincide and ties happen.
            let mut at = || v((rnd() * 40.0).floor() / 2.0, (rnd() * 40.0).floor() / 2.0);
            let mut items = Vec::new();
            for id in 1..=30_u64 {
                let (a, b, c, d) = (at(), at(), at(), at());
                let shape = match id % 5 {
                    0 => Shape::Point(a),
                    1 => Shape::Line(Line::new(a, b)),
                    2 => Shape::Circle(Circle::new(a, a.distance(b).max(0.5))),
                    3 => Shape::Arc(Arc::new(a, b, a + (b - a).perp())),
                    _ => Shape::Cubic(locus_geom::Cubic::new(a, b, c, d)),
                };
                items.push(item(id, shape));
            }
            for _ in 0..40 {
                let near = items[(rnd() * 30.0) as usize].bbox;
                let cursor = v(
                    near.min.x + (near.max.x - near.min.x) * rnd() + rnd() - 0.5,
                    near.min.y + (near.max.y - near.min.y) * rnd() + rnd() - 0.5,
                );
                let skip: BTreeSet<EntityId> = (1..=30_u64)
                    .filter(|_| rnd() < 0.15)
                    .map(EntityId::new)
                    .collect();
                let full: Vec<Item> = items
                    .iter()
                    .filter(|i| !skip.contains(&i.id))
                    .map(|i| Item {
                        bbox: everywhere,
                        ..i.clone()
                    })
                    .collect();
                for ticks in 0..16_u32 {
                    let opts = Options {
                        enabled: ticks & 1 != 0,
                        geometry: ticks & 2 != 0,
                        curves: ticks & 4 != 0,
                        grid: (ticks & 8 != 0).then_some(1.0),
                        tol: 0.4,
                    };
                    let want = infer(&full, opts, Tool::Select, None, true, cursor);
                    let got = infer_drag(&items, &skip, opts, cursor);
                    assert_eq!(got, want, "drag at {cursor:?}, ticks {ticks}");
                    let kinds = [
                        want.point.is_some(),
                        want.on_curve.is_some(),
                        want.on_curve2.is_some(),
                        want.midpoint_of.is_some(),
                        want.guide.is_some(),
                        want.point.is_none() && want.on_curve.is_none(),
                    ];
                    for (n, k) in snapped.iter_mut().zip(kinds) {
                        *n += usize::from(k);
                    }
                }
            }
        }
        // Every kind of pick came up, or the test proves nothing about it.
        assert!(snapped.iter().all(|&n| n > 100), "{snapped:?}");
    }
}
