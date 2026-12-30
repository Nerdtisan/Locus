// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where the copies of a pattern on a path go (#629, SPEC §6.2.1).
//!
//! The sources stay where they are. Each copy puts the centre of the sources'
//! bounding box on the path (or `offset` to one side of it), turned as
//! [`Rotation`] says.

use crate::document::Document;
use crate::entity::Geom;
use crate::error::DocError;
use crate::ids::EntityId;
use crate::recipe::{self, MAX_INSTANCES, RecipeKind, Rotation, Spread, Xf};
use locus_geom::Vec2;

/// Shorter than this, in mm or radians, is "the same place".
const SAME: f64 = 1e-6;

/// The parameters of [`crate::recipe::RecipeKind::AlongPath`].
pub(crate) struct Along<'a> {
    pub curves: &'a [EntityId],
    pub spread: &'a Spread,
    pub start: &'a str,
    pub end: &'a str,
    pub offset: &'a str,
    pub rotation: Rotation,
    /// Travel against the path's own direction.
    pub flip: bool,
    /// The user's Flip direction, part of `flip`. It changes which end the
    /// copies start from, not which way up they are.
    pub user_flip: bool,
}

fn invalid(message: &str) -> DocError {
    DocError::Invalid(format!("pattern on a path: {message}"))
}

/// One map per copy.
pub(crate) fn slots(
    doc: &Document,
    a: &Along<'_>,
    sources: &[EntityId],
) -> Result<Vec<Xf>, DocError> {
    let l = layout(doc, a, sources)?;
    let offset = value(doc, a.offset)?;
    let Some(anchor) = centre(doc, sources) else {
        return Ok(Vec::new());
    };
    let run = &l.run;
    let from = run.path.at(run.lo).1;
    let mut out = Vec::with_capacity(l.n);
    #[allow(clippy::cast_precision_loss)]
    for i in 0..l.n {
        let s = run.lo + l.step * i as f64;
        let s = if run.closed {
            s.rem_euclid(run.length)
        } else {
            s.min(run.length)
        };
        let (p, dir) = run.path.at(s);
        let angle = match a.rotation {
            Rotation::Along => {
                let up = if a.user_flip { -dir } else { dir };
                up.y.atan2(up.x)
            }
            Rotation::FromStart => from.cross(dir).atan2(from.dot(dir)),
            Rotation::Upright => 0.0,
        };
        let t = p + dir.perp() * offset - anchor;
        // The sources already are this copy.
        if t.length() <= SAME && angle.abs() <= SAME {
            continue;
        }
        out.push(Xf::Rigid {
            c: anchor,
            angle,
            t,
        });
    }
    Ok(out)
}

/// The stretch of the path between Start and End.
struct Run {
    path: Polyline,
    closed: bool,
    length: f64,
    /// Where Start is along the path, and the length from there to End.
    lo: f64,
    span: f64,
    start: f64,
    end: f64,
}

impl Run {
    /// Copies go all round a closed path with no End.
    fn all_round(&self) -> bool {
        self.closed && self.end <= SAME
    }
}

struct Layout {
    run: Run,
    n: usize,
    step: f64,
}

fn value(doc: &Document, src: &str) -> Result<f64, DocError> {
    let v = recipe::eval(doc, src)?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(invalid("a distance must be a number"))
    }
}

fn run(doc: &Document, a: &Along<'_>) -> Result<Run, DocError> {
    let (mut pts, closed) = crate::path_text::travel(doc, a.curves)?;
    if a.flip {
        pts.reverse();
    }
    if closed
        && let (Some(first), Some(last)) = (pts.first().copied(), pts.last().copied())
        && last.distance(first) > SAME
    {
        pts.push(first);
    }
    let path = Polyline::new(pts);
    let length = path.length();
    if !length.is_finite() || length <= SAME {
        return Err(invalid("the path has no length"));
    }
    let (start, end) = (value(doc, a.start)?, value(doc, a.end)?);
    if end < 0.0 || (!closed && start < 0.0) {
        return Err(invalid("Start and End can't be negative"));
    }
    // On a closed path Start moves the first copy round, any distance.
    let lo = if closed {
        start.rem_euclid(length)
    } else {
        start
    };
    let span = if closed {
        length - end
    } else {
        length - end - start
    };
    if span <= SAME {
        return Err(invalid("Start and End leave no path to put copies on"));
    }
    Ok(Run {
        path,
        closed,
        length,
        lo,
        span,
        start,
        end,
    })
}

/// How far the sources reach along the path (#755): across their own box
/// when they lie along it, otherwise the way the path runs at Start.
fn size_along(doc: &Document, rotation: Rotation, run: &Run, sources: &[EntityId]) -> f64 {
    let u = match rotation {
        Rotation::Along => Vec2::new(1.0, 0.0),
        Rotation::FromStart | Rotation::Upright => run.path.at(run.lo).1,
    };
    let (drawn, circles) = outline(doc, sources);
    let round = circles
        .iter()
        .flat_map(|(c, r)| [c.dot(u) - r, c.dot(u) + r]);
    let (lo, hi) = drawn
        .iter()
        .map(|p| p.dot(u))
        .chain(round)
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| {
            (lo.min(x), hi.max(x))
        });
    (hi - lo).max(0.0)
}

fn layout(doc: &Document, a: &Along<'_>, sources: &[EntityId]) -> Result<Layout, DocError> {
    let run = run(doc, a)?;
    let every = |step: f64| -> Result<(usize, f64), DocError> {
        if step <= SAME {
            return Err(invalid("the spacing must be more than 0"));
        }
        // All round, a copy on the far end would sit on the first one.
        let reach = if run.all_round() {
            run.span - SAME
        } else {
            run.span + SAME
        };
        let n = (reach / step).floor() + 1.0;
        if n > MAX_INSTANCES as f64 {
            return Err(DocError::InstanceLimit {
                requested: MAX_INSTANCES + 1,
                limit: MAX_INSTANCES,
            });
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok((n as usize, step))
    };
    #[allow(clippy::cast_precision_loss)]
    let (n, step) = match a.spread {
        Spread::Count(src) => {
            let n = recipe::eval_count(doc, src)?;
            let gaps = if run.all_round() {
                n
            } else {
                n.saturating_sub(1)
            };
            (
                n,
                if gaps == 0 {
                    0.0
                } else {
                    run.span / gaps as f64
                },
            )
        }
        Spread::Spacing(src) => every(value(doc, src)?)?,
        Spread::Percent(src) => {
            let percent = value(doc, src)?;
            let size = size_along(doc, a.rotation, &run, sources);
            if size <= SAME {
                return Err(invalid(
                    "the objects have no width along the path; use Spacing",
                ));
            }
            every(size * percent / 100.0)?
        }
    };
    if n > MAX_INSTANCES {
        return Err(DocError::InstanceLimit {
            requested: n,
            limit: MAX_INSTANCES,
        });
    }
    Ok(Layout { run, n, step })
}

fn along(kind: &RecipeKind) -> Option<Along<'_>> {
    let RecipeKind::AlongPath {
        curves,
        spread,
        start,
        end,
        offset,
        rotation,
        flip,
        reverse,
    } = kind
    else {
        return None;
    };
    Some(Along {
        curves,
        spread,
        start,
        end,
        offset,
        rotation: *rotation,
        flip: flip != reverse,
        user_flip: *flip,
    })
}

/// Where a pattern's Start and End are on its path, for the canvas handles
/// (#755).
#[derive(Debug, Clone, PartialEq)]
pub struct Ends {
    /// The path in the direction of travel; a closed one ends on its start.
    pub path: Vec<Vec2>,
    pub closed: bool,
    pub length: f64,
    /// How far along `path` Start and End are.
    pub start_at: f64,
    pub end_at: f64,
    /// Start's and End's distances, as the recipe counts them.
    pub start: f64,
    pub end: f64,
}

/// Start and End of `kind` on its path; `None` if it isn't a pattern on a
/// path, or its path or distances don't work out.
#[must_use]
pub fn ends(doc: &Document, kind: &RecipeKind) -> Option<Ends> {
    let run = run(doc, &along(kind)?).ok()?;
    let back = run.lo + run.span;
    let end_at = if run.closed {
        back.rem_euclid(run.length)
    } else {
        back
    };
    Some(Ends {
        closed: run.closed,
        length: run.length,
        start_at: run.lo,
        end_at,
        start: run.start,
        end: run.end,
        path: run.path.pts,
    })
}

/// What a pattern on a path works out to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measure {
    pub count: usize,
    /// From one copy to the next, mm.
    pub step: f64,
    /// The sources' size along the path, mm: what 100 % is.
    pub size: f64,
}

/// For keeping the copies where they are when Count, Spacing and % are
/// switched (#755).
#[must_use]
pub fn measure(doc: &Document, kind: &RecipeKind, sources: &[EntityId]) -> Option<Measure> {
    let a = along(kind)?;
    let l = layout(doc, &a, sources).ok()?;
    Some(Measure {
        count: l.n,
        step: l.step,
        size: size_along(doc, a.rotation, &l.run, sources),
    })
}

/// Where each copy of `kind` goes, without touching the document: a turn
/// about the first value by the angle (radians), then a move by the last.
/// The live preview of a dragged handle (#755).
pub fn copies(
    doc: &Document,
    kind: &RecipeKind,
    sources: &[EntityId],
) -> Result<Vec<(Vec2, f64, Vec2)>, DocError> {
    let Some(a) = along(kind) else {
        return Ok(Vec::new());
    };
    Ok(slots(doc, &a, sources)?
        .into_iter()
        .filter_map(|xf| match xf {
            Xf::Rigid { c, angle, t } => Some((c, angle, t)),
            _ => None,
        })
        .collect())
}

/// What the sources draw, as points on their curves (their points when they
/// draw no curves), and their circles.
fn outline(doc: &Document, sources: &[EntityId]) -> (Vec<Vec2>, Vec<(Vec2, f64)>) {
    let closure = recipe::closure(doc, sources);
    let mut drawn: Vec<Vec2> = Vec::new();
    let mut circles = Vec::new();
    for id in &closure {
        let Some(e) = doc.entity(*id) else { continue };
        if e.construction {
            continue;
        }
        let steps = (0..=64).map(|k| f64::from(k) / 64.0);
        if let Some(l) = doc.line(*id) {
            drawn.extend([l.a, l.b]);
        } else if let Some(c) = doc.circle(*id) {
            circles.push((c.center, c.radius));
        } else if let Some(arc) = doc.arc(*id) {
            drawn.extend(steps.map(|t| arc.eval(t)));
        } else if let Some(cubic) = doc.cubic(*id) {
            drawn.extend(steps.map(|t| cubic.eval(t)));
        }
    }
    if drawn.is_empty() && circles.is_empty() {
        drawn = closure
            .iter()
            .filter_map(|id| match doc.entity(*id)?.geom {
                Geom::Point { pos } => Some(pos),
                _ => None,
            })
            .collect();
    }
    (drawn, circles)
}

/// The centre of the box round [`outline`].
fn centre(doc: &Document, sources: &[EntityId]) -> Option<Vec2> {
    let (mut drawn, circles) = outline(doc, sources);
    for (c, radius) in circles {
        let r = Vec2::new(radius, radius);
        drawn.extend([c - r, c + r]);
    }
    let first = *drawn.first()?;
    let (lo, hi) = drawn.iter().fold((first, first), |(lo, hi), p| {
        (
            Vec2::new(lo.x.min(p.x), lo.y.min(p.y)),
            Vec2::new(hi.x.max(p.x), hi.y.max(p.y)),
        )
    });
    Some((lo + hi) * 0.5)
}

struct Polyline {
    pts: Vec<Vec2>,
    cum: Vec<f64>,
}

impl Polyline {
    fn new(mut pts: Vec<Vec2>) -> Self {
        pts.dedup_by(|a, b| a.distance(*b) <= 1e-9);
        let mut cum = Vec::with_capacity(pts.len());
        let mut total = 0.0;
        cum.push(0.0);
        for w in pts.windows(2) {
            total += w[0].distance(w[1]);
            cum.push(total);
        }
        Self { pts, cum }
    }

    fn length(&self) -> f64 {
        if self.pts.len() < 2 {
            return 0.0;
        }
        self.cum.last().copied().unwrap_or(0.0)
    }

    /// The point `s` mm along, and the unit direction of travel there. Only
    /// called on a path with length, so there is at least one segment.
    fn at(&self, s: f64) -> (Vec2, Vec2) {
        let last = self.pts.len() - 2;
        let i = self
            .cum
            .partition_point(|c| *c <= s)
            .saturating_sub(1)
            .min(last);
        let (a, b) = (self.pts[i], self.pts[i + 1]);
        let dir = (b - a).normalized(0.0).unwrap_or(Vec2::new(1.0, 0.0));
        (a + dir * (s - self.cum[i]), dir)
    }
}
