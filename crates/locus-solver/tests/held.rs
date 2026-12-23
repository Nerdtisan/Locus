// SPDX-License-Identifier: AGPL-3.0-or-later

//! Parts of a sketch that are already satisfied are left exactly as they are
//! while another part is solved (#848).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_geom::Vec2;
use locus_solver::{ConstraintKind, LmSolver, PointId, Sketch, Solver};

/// The converged residual (mm) below which a part needs no solving.
const DONE: f64 = 1e-10;

/// A point on a slanted line, off it by `off`, and apart from that a line
/// that should be horizontal and isn't.
struct Two {
    sk: Sketch,
    far: [PointId; 3],
    near: [PointId; 2],
}

fn two(off: f64) -> Two {
    let mut sk = Sketch::default();
    let a = sk.point(0.0, 0.0);
    let b = sk.point(10.3, 7.7);
    let p = sk.point(10.3 * 0.37, 7.7 * 0.37 + off);
    let slant = sk.line(a, b);
    sk.constrain(ConstraintKind::PointOnCurve(p, slant));
    let c = sk.point(100.0, 100.0);
    let d = sk.point(120.0, 101.0);
    let flat = sk.line(c, d);
    sk.constrain(ConstraintKind::Horizontal(flat));
    Two {
        sk,
        far: [a, b, p],
        near: [c, d],
    }
}

fn bits(sk: &Sketch, points: &[PointId]) -> Vec<(u64, u64)> {
    points
        .iter()
        .map(|p| {
            let at = sk.point_at(*p).unwrap();
            (at.x.to_bits(), at.y.to_bits())
        })
        .collect()
}

/// How far the point is off its line.
fn off_line(t: &Two) -> f64 {
    let [a, b, p] = t.far.map(|p| t.sk.point_at(p).unwrap());
    ((b - a).cross(p - a) / (b - a).length()).abs()
}

#[test]
fn a_satisfied_part_is_not_touched_by_solving_another() {
    // Off by less than the converged residual, but not by nothing: a step
    // for the whole sketch would move it.
    let mut t = two(1e-12);
    let was = bits(&t.sk, &t.far);
    let rep = LmSolver::new().solve(&mut t.sk).unwrap();
    assert!(rep.converged);
    assert_eq!(bits(&t.sk, &t.far), was);
    let [c, d] = t.near.map(|p| t.sk.point_at(p).unwrap());
    assert!((c.y - d.y).abs() < DONE, "{c:?} {d:?}");
}

#[test]
fn a_drag_leaves_the_parts_it_cannot_reach() {
    let mut t = two(1e-12);
    let mut solver = LmSolver::new();
    let was = bits(&t.sk, &t.far);
    for i in 0..50 {
        let to = Vec2::new(120.0 + f64::from(i) * 0.1, 101.0 + f64::from(i) * 0.3);
        let rep = solver.drag(&mut t.sk, t.near[1], to).unwrap();
        assert!(rep.converged && rep.at_target, "{rep:?}");
        assert_eq!(bits(&t.sk, &t.far), was);
    }
}

#[test]
fn small_moves_do_not_add_up() {
    let mut t = two(0.0);
    let mut solver = LmSolver::new();
    for _ in 0..200 {
        // Each nudge alone is inside what counts as converged.
        let at = t.sk.points[t.far[2].index()].at;
        t.sk.points[t.far[2].index()].at = at + Vec2::new(0.0, 3e-11);
        assert!(solver.solve(&mut t.sk).unwrap().converged);
        assert!(off_line(&t) < DONE, "{}", off_line(&t));
    }
}
