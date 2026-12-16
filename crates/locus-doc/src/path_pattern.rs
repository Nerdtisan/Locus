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
use crate::recipe::{self, MAX_INSTANCES, Rotation, Spread, Xf};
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
    let value = |src: &str| -> Result<f64, DocError> {
        let v = recipe::eval(doc, src)?;
        if v.is_finite() {
            Ok(v)
        } else {
            Err(invalid("a distance must be a number"))
        }
    };
    let (start, end, offset) = (value(a.start)?, value(a.end)?, value(a.offset)?);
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
    let all_round = closed && end <= SAME;
    #[allow(clippy::cast_precision_loss)]
    let (n, step) = match a.spread {
        Spread::Count(src) => {
            let n = recipe::eval_count(doc, src)?;
            let gaps = if all_round { n } else { n.saturating_sub(1) };
            (n, if gaps == 0 { 0.0 } else { span / gaps as f64 })
        }
        Spread::Spacing(src) => {
            let step = value(src)?;
            if step <= SAME {
                return Err(invalid("the spacing must be more than 0"));
            }
            // All round, a copy on the far end would sit on the first one.
            let reach = if all_round { span - SAME } else { span + SAME };
            let n = (reach / step).floor() + 1.0;
            if n > MAX_INSTANCES as f64 {
                return Err(DocError::InstanceLimit {
                    requested: MAX_INSTANCES + 1,
                    limit: MAX_INSTANCES,
                });
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            (n as usize, step)
        }
    };
    if n > MAX_INSTANCES {
        return Err(DocError::InstanceLimit {
            requested: n,
            limit: MAX_INSTANCES,
        });
    }
    let Some(anchor) = centre(doc, sources) else {
        return Ok(Vec::new());
    };
    let from = path.at(lo).1;
    let mut out = Vec::with_capacity(n);
    #[allow(clippy::cast_precision_loss)]
    for i in 0..n {
        let s = lo + step * i as f64;
        let s = if closed {
            s.rem_euclid(length)
        } else {
            s.min(length)
        };
        let (p, dir) = path.at(s);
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

/// The centre of the box round what the sources draw, or round their points
/// when they draw no curves.
fn centre(doc: &Document, sources: &[EntityId]) -> Option<Vec2> {
    let closure = recipe::closure(doc, sources);
    let mut drawn: Vec<Vec2> = Vec::new();
    for id in &closure {
        let Some(e) = doc.entity(*id) else { continue };
        if e.construction {
            continue;
        }
        let steps = (0..=64).map(|k| f64::from(k) / 64.0);
        if let Some(l) = doc.line(*id) {
            drawn.extend([l.a, l.b]);
        } else if let Some(c) = doc.circle(*id) {
            let r = Vec2::new(c.radius, c.radius);
            drawn.extend([c.center - r, c.center + r]);
        } else if let Some(arc) = doc.arc(*id) {
            drawn.extend(steps.map(|t| arc.eval(t)));
        } else if let Some(cubic) = doc.cubic(*id) {
            drawn.extend(steps.map(|t| cubic.eval(t)));
        }
    }
    if drawn.is_empty() {
        drawn = closure
            .iter()
            .filter_map(|id| match doc.entity(*id)?.geom {
                Geom::Point { pos } => Some(pos),
                _ => None,
            })
            .collect();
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
