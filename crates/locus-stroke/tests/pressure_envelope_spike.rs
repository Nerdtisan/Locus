// SPDX-License-Identifier: AGPL-3.0-or-later

//! #688 spike: the outline of an elliptical nib whose size k(s) varies along
//! a path (ADR 0019 S2 extended). Self-contained: it checks the maths the
//! real implementation will use against a brute-force union of nib copies,
//! so the production code can be written against a result already measured.
//!
//! The union of E_s = C(s) + k(s)·E (E a convex nib at the origin) has the
//! support function H(n) = max_s [ n·C(s) + k(s)·h(n) ], so its boundary is
//! the envelope: at each s the point C(s) + k(s)·p*(n), with n the unit
//! normal where  n·C'(s) + k'(s)·h(n) = 0  (h the nib's support function,
//! p* its support point). With k' = 0 that is the usual n ⊥ C'. Otherwise
//! n tips towards the tangent by q = n·T = -k'·h/|C'|, solved by a few
//! fixed-point steps. |q| < 1 is the condition: if the nib grows faster
//! than the pen travels the sides vanish and only the bigger copy remains.

use core::f64::consts::{PI, TAU};

type V = [f64; 2];

fn add(a: V, b: V) -> V {
    [a[0] + b[0], a[1] + b[1]]
}
fn mul(a: V, k: f64) -> V {
    [a[0] * k, a[1] * k]
}
fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}
fn len(a: V) -> f64 {
    dot(a, a).sqrt()
}
fn perp(a: V) -> V {
    [-a[1], a[0]]
}

#[derive(Clone, Copy)]
struct Nib {
    a: f64,
    b: f64,
    angle: f64,
}

impl Nib {
    fn axes(&self) -> (V, V) {
        let u = [self.angle.cos(), self.angle.sin()];
        (u, perp(u))
    }
    fn h(&self, n: V) -> f64 {
        let (u, v) = self.axes();
        ((self.a * dot(n, u)).powi(2) + (self.b * dot(n, v)).powi(2)).sqrt()
    }
    fn support(&self, n: V) -> V {
        let (u, v) = self.axes();
        let h = self.h(n);
        if h < 1e-12 {
            return [0.0; 2];
        }
        add(
            mul(u, self.a * self.a * dot(n, u) / h),
            mul(v, self.b * self.b * dot(n, v) / h),
        )
    }
    /// Is `p` (relative to the copy's centre) inside the nib scaled by `k`?
    fn inside(&self, p: V, k: f64) -> bool {
        let (u, v) = self.axes();
        if self.b < 1e-9 {
            // A flat nib has no area: a point is on it within a hair.
            return false;
        }
        (dot(p, u) / (k * self.a)).powi(2) + (dot(p, v) / (k * self.b)).powi(2) <= 1.0
    }
}

struct Case {
    name: &'static str,
    c: fn(f64) -> V,
    dc: fn(f64) -> V,
    k: fn(f64) -> f64,
    dk: fn(f64) -> f64,
    nib: Nib,
    closed: bool,
}

/// One side of the outline at `s`: its point and |q|.
fn side(case: &Case, s: f64, sign: f64) -> (V, f64) {
    let (c, dc) = ((case.c)(s), (case.dc)(s));
    let (k, dk) = ((case.k)(s), (case.dk)(s));
    let speed = len(dc);
    let t = mul(dc, 1.0 / speed);
    let nrm = perp(t);
    let mut n = mul(nrm, sign);
    let mut q = 0.0;
    for _ in 0..40 {
        q = (-dk * case.nib.h(n) / speed).clamp(-0.999, 0.999);
        n = add(mul(nrm, sign * (1.0 - q * q).sqrt()), mul(t, q));
    }
    (add(c, mul(case.nib.support(n), k)), q.abs())
}

/// Nonzero winding number of `poly` around `p`.
fn winding(poly: &[V], p: V) -> i32 {
    let mut w = 0;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        let cross = (b[0] - a[0]) * (p[1] - a[1]) - (p[0] - a[0]) * (b[1] - a[1]);
        if a[1] <= p[1] {
            if b[1] > p[1] && cross > 0.0 {
                w += 1;
            }
        } else if b[1] <= p[1] && cross < 0.0 {
            w -= 1;
        }
    }
    w
}

struct Report {
    mismatch: f64,
    max_q: f64,
    truth: usize,
}

fn run(case: &Case) -> Report {
    const N: usize = 600;
    let steps = N;
    let at = |i: usize| i as f64 / steps as f64;
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let mut max_q: f64 = 0.0;
    for i in 0..=steps {
        let (l, ql) = side(case, at(i), 1.0);
        let (r, qr) = side(case, at(i), -1.0);
        left.push(l);
        right.push(r);
        max_q = max_q.max(ql).max(qr);
    }
    // Sides: left forward, right back. A closed path gets two loops.
    let polys: Vec<Vec<V>> = if case.closed {
        vec![left.clone(), right.clone()]
    } else {
        let mut p = left.clone();
        p.extend(right.iter().rev());
        vec![p]
    };
    let copies: Vec<(V, f64)> = if case.closed {
        Vec::new()
    } else {
        [0.0, 1.0]
            .iter()
            .map(|s| ((case.c)(*s), (case.k)(*s)))
            .collect()
    };
    // The brute force: any of 4000 copies along the path covers the point.
    let dense: Vec<(V, f64)> = (0..=1500)
        .map(|i| {
            let s = i as f64 / 1500.0;
            ((case.c)(s), (case.k)(s))
        })
        .collect();
    let all: Vec<V> = left.iter().chain(&right).copied().collect();
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for p in &all {
        for d in 0..2 {
            lo[d] = lo[d].min(p[d]);
            hi[d] = hi[d].max(p[d]);
        }
    }
    let grid = 160usize;
    let (mut bad, mut truth) = (0usize, 0usize);
    for gy in 0..grid {
        for gx in 0..grid {
            let p = [
                lo[0] + (hi[0] - lo[0]) * (gx as f64 + 0.5) / grid as f64,
                lo[1] + (hi[1] - lo[1]) * (gy as f64 + 0.5) / grid as f64,
            ];
            let want = dense
                .iter()
                .any(|(c, k)| case.nib.inside([p[0] - c[0], p[1] - c[1]], *k));
            let mut got = copies
                .iter()
                .any(|(c, k)| case.nib.inside([p[0] - c[0], p[1] - c[1]], *k));
            if case.closed {
                // Between the two loops.
                got = (winding(&polys[0], p) != 0) != (winding(&polys[1], p) != 0);
            } else {
                got |= winding(&polys[0], p) != 0;
            }
            truth += usize::from(want);
            bad += usize::from(want != got);
        }
    }
    Report {
        mismatch: bad as f64 / truth.max(1) as f64,
        max_q,
        truth,
    }
}

fn nibs() -> [(&'static str, Nib); 3] {
    [
        (
            "oval",
            Nib {
                a: 3.0,
                b: 1.0,
                angle: 0.5,
            },
        ),
        // Thin, but wider than the test grid's cell (0.18 mm): a truly flat
        // nib has no area to compare, and its jumps are cut as `nib.rs` does.
        (
            "thin",
            Nib {
                a: 3.0,
                b: 0.4,
                angle: 0.5,
            },
        ),
        (
            "round",
            Nib {
                a: 2.0,
                b: 2.0,
                angle: 0.0,
            },
        ),
    ]
}

fn line(s: f64) -> V {
    [40.0 * s, 0.0]
}
fn dline(_: f64) -> V {
    [40.0, 0.0]
}
fn arc(s: f64) -> V {
    let t = 1.5 * PI * s;
    [20.0 * t.cos(), 20.0 * t.sin()]
}
fn darc(s: f64) -> V {
    let t = 1.5 * PI * s;
    let w = 1.5 * PI * 20.0;
    [-w * t.sin(), w * t.cos()]
}
fn circle(s: f64) -> V {
    [20.0 * (TAU * s).cos(), 20.0 * (TAU * s).sin()]
}
fn dcircle(s: f64) -> V {
    let w = TAU * 20.0;
    [-w * (TAU * s).sin(), w * (TAU * s).cos()]
}
fn ramp(s: f64) -> f64 {
    0.4 + 1.2 * s
}
fn dramp(_: f64) -> f64 {
    1.2
}
fn wave(s: f64) -> f64 {
    1.0 + 0.6 * (4.0 * PI * s).sin()
}
fn dwave(s: f64) -> f64 {
    0.6 * 4.0 * PI * (4.0 * PI * s).cos()
}

#[test]
fn the_envelope_matches_the_union_of_nib_copies() {
    type P = (&'static str, fn(f64) -> V, fn(f64) -> V, bool);
    type K = (&'static str, fn(f64) -> f64, fn(f64) -> f64);
    let paths: [P; 3] = [
        ("line", line, dline, false),
        ("arc", arc, darc, false),
        ("circle", circle, dcircle, true),
    ];
    let ks: [K; 2] = [("ramp", ramp, dramp), ("wave", wave, dwave)];
    let mut worst: f64 = 0.0;
    for (pn, c, dc, closed) in paths {
        for (kn, k, dk) in ks {
            for (nn, nib) in nibs() {
                if closed && kn == "ramp" {
                    // k jumps at the seam; production stamps a nib copy at
                    // a seam as it does at corners. Pressure has no seam on
                    // a painted stroke, which is open.
                    continue;
                }
                let case = Case {
                    name: "",
                    c,
                    dc,
                    k,
                    dk,
                    nib,
                    closed,
                };
                let r = run(&case);
                println!(
                    "{pn:6} {kn:5} {nn:5}: mismatch {:.3} %  max |q| {:.3}  (area px {})",
                    r.mismatch * 100.0,
                    r.max_q,
                    r.truth
                );
                let _ = case.name;
                assert!(r.max_q < 0.95, "{pn} {kn} {nn}: the sides vanish");
                worst = worst.max(r.mismatch);
                assert!(
                    r.mismatch < 0.01,
                    "{pn} {kn} {nn}: {:.3} %",
                    r.mismatch * 100.0
                );
            }
        }
    }
    println!("worst mismatch {:.3} %", worst * 100.0);
}

/// The ramp's end (k from 0.4 to 1.6 over 40 mm) is the steepest case that
/// stays inside the condition for the nib above; a growth rate past it is
/// where the production code must fall back to the larger copy.
#[test]
fn growth_faster_than_travel_is_detected() {
    fn jump(s: f64) -> f64 {
        0.3 + 2.4 / (1.0 + (-(s - 0.5) * 80.0).exp())
    }
    fn djump(s: f64) -> f64 {
        let e = (-(s - 0.5) * 80.0).exp();
        2.4 * 80.0 * e / (1.0 + e).powi(2)
    }
    let case = Case {
        name: "jump",
        c: line,
        dc: dline,
        k: jump,
        dk: djump,
        nib: nibs()[0].1,
        closed: false,
    };
    let r = run(&case);
    println!(
        "jump: mismatch {:.3} %  max |q| {:.3}",
        r.mismatch * 100.0,
        r.max_q
    );
    assert!(r.max_q > 0.95, "the sides' condition fails, and is seen");
}
