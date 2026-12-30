// SPDX-License-Identifier: AGPL-3.0-or-later

//! Move, rotate and scale a selection (SPEC §6.2), respecting constraints,
//! as one compound command.
//!
//! In place, the selection's points are pinned at their transformed
//! positions and the sketch is solved on a scratch copy: other geometry
//! follows where constraints tie it to the selection. If the pinned solve
//! can't converge, the constraints in the conflicting set are returned
//! ([`ModifyError::Blocked`], never an empty list) for the UI to name, and
//! nothing changes. Anything else that forbids it is told in words
//! ([`ModifyError::Refused`]).
//!
//! What a recipe generated (pattern, mirror and offset copies) can't be
//! written, only re-derived, so in place it stands for the recipe's sources:
//! moving a pattern, or any of its copies, moves what it copies (#537). The
//! command then writes the solved positions, so applying it re-solves to the
//! same place.
//!
//! As a copy, new geometry is added at the transformed position with the
//! constraints that lie wholly inside the selection (dimensions scaled with
//! it; horizontal / vertical ones dropped from a rotated copy, since they no
//! longer hold). The original is untouched, so nothing can block a copy.

use crate::command::{Command, Editor};
use crate::constraint::Constraint;
use crate::document::Document;
use crate::entity::Geom;
use crate::ids::{ConstraintId, EntityId, RecipeId};
use crate::modify::{Builder, ModifyError, Plan, retarget};
use crate::recipe::{Axis, RecipeKind};
use crate::solve::Sketcher;
use locus_geom::{Aabb, SOLVER_TOL, Vec2};
use std::collections::{BTreeMap, BTreeSet};

/// A rigid motion or a uniform scale.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Transform {
    Move(Vec2),
    /// About `center`, CCW, radians.
    Rotate {
        center: Vec2,
        angle: f64,
    },
    /// About `center`, by `factor` (> 0).
    Scale {
        center: Vec2,
        factor: f64,
    },
    /// About `center`, by `sx` along the axis at `angle` (radians, CCW
    /// from +x) and `sy` across it, both > 0 (#463, owner decision
    /// 2026-11-24). References only: a circle doesn't stay a circle, so
    /// the shapes' tools never make one.
    Stretch {
        center: Vec2,
        sx: f64,
        sy: f64,
        angle: f64,
    },
}

impl Transform {
    /// Where `t` takes the point `p`.
    #[must_use]
    pub fn point(&self, p: Vec2) -> Vec2 {
        match *self {
            Transform::Move(d) => p + d,
            Transform::Rotate { center, angle } => {
                let (s, c) = angle.sin_cos();
                let q = p - center;
                center + Vec2::new(q.x * c - q.y * s, q.x * s + q.y * c)
            }
            Transform::Scale { center, factor } => center + (p - center) * factor,
            Transform::Stretch {
                center,
                sx,
                sy,
                angle,
            } => {
                let (s, c) = angle.sin_cos();
                let q = p - center;
                // Into the stretch's axes, scale, and back.
                let (u, v) = (q.x * c + q.y * s, -q.x * s + q.y * c);
                let (u, v) = (u * sx, v * sy);
                center + Vec2::new(u * c - v * s, u * s + v * c)
            }
        }
    }

    /// What `t` makes of a length `l`.
    #[must_use]
    pub fn length(&self, l: f64) -> f64 {
        match *self {
            Transform::Scale { factor, .. } => l * factor,
            // A stretch has no single length factor; this is the area's.
            Transform::Stretch { sx, sy, .. } => l * (sx * sy).abs().sqrt(),
            _ => l,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        match *self {
            Transform::Move(d) => d.is_finite(),
            Transform::Rotate { center, angle } => center.is_finite() && angle.is_finite(),
            Transform::Scale { center, factor } => {
                center.is_finite() && factor.is_finite() && factor > SOLVER_TOL
            }
            Transform::Stretch {
                center,
                sx,
                sy,
                angle,
            } => {
                center.is_finite()
                    && angle.is_finite()
                    && [sx, sy].iter().all(|f| f.is_finite() && *f > SOLVER_TOL)
            }
        }
    }

    fn label(&self, copy: bool) -> &'static str {
        match (self, copy) {
            (Transform::Move(_), false) => "Move",
            (Transform::Move(_), true) => "Copy (move)",
            (Transform::Rotate { .. }, false) => "Rotate",
            (Transform::Rotate { .. }, true) => "Copy (rotate)",
            (Transform::Scale { .. }, false) => "Scale",
            (Transform::Scale { .. }, true) => "Copy (scale)",
            (Transform::Stretch { .. }, false) => "Scale",
            (Transform::Stretch { .. }, true) => "Copy (scale)",
        }
    }
}

/// `sel` with everything a recipe generated replaced by the recipe's sources
/// (#537): copies follow their sources, so those are what moves. Through
/// recipes of recipes, down to real geometry.
///
/// A mirror's copy goes the opposite way from its source, so on its own it
/// is refused; with its source it simply follows.
/// Returns the real geometry, and the recipes whose copies were selected.
fn movable(
    doc: &Document,
    sel: &[EntityId],
) -> Result<(Vec<EntityId>, BTreeSet<RecipeId>), ModifyError> {
    let driven = doc.driven_entities();
    let mut seen = BTreeSet::new();
    let mut out = BTreeSet::new();
    let mut recipes = BTreeSet::new();
    let mut todo: Vec<EntityId> = sel.to_vec();
    while let Some(id) = todo.pop() {
        if !seen.insert(id) {
            continue;
        }
        match driven.get(&id) {
            None => {
                out.insert(id);
            }
            Some(rid) => {
                if recipes.insert(*rid)
                    && let Some(r) = doc.recipe(*rid)
                    && !matches!(r.kind, RecipeKind::Mirror { .. })
                {
                    todo.extend(&r.sources);
                }
            }
        }
    }
    for rid in &recipes {
        let Some(r) = doc.recipe(*rid) else { continue };
        if matches!(r.kind, RecipeKind::Mirror { .. })
            && !r.sources.iter().any(|s| seen.contains(s))
        {
            return Err(ModifyError::Refused(
                "A mirrored copy follows its source: move the source or the mirror line".to_owned(),
            ));
        }
    }
    Ok((out.into_iter().collect(), recipes))
}

/// What Rotate and Scale do to a pattern in the selection (#558).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatternMode {
    /// Whole when any of the pattern's copies is selected, else whatever
    /// the transform does to its source.
    #[default]
    Auto,
    /// The arrangement turns or scales about the pivot as one rigid object:
    /// a linear pattern's directions (and spacings, scaled) and a circular
    /// one's centre go with it.
    Whole,
    /// Every copy turns or scales in place about its own centre; the
    /// arrangement stays put and the pivot isn't used.
    Each,
}

/// The patterns in a selection: those with a copy selected, and those with
/// only (some of) their source.
#[must_use]
pub fn patterns_in(doc: &Document, sel: &[EntityId]) -> (Vec<RecipeId>, Vec<RecipeId>) {
    let Ok((real, reached)) = movable(doc, sel) else {
        return (Vec::new(), Vec::new());
    };
    let real: BTreeSet<EntityId> = real.into_iter().collect();
    let mut by_copy = Vec::new();
    let mut by_source = Vec::new();
    for (rid, r) in doc.recipes() {
        if !r.kind.is_pattern() {
            continue;
        }
        if reached.contains(rid) {
            by_copy.push(*rid);
        } else if crate::recipe::closure(doc, &r.sources)
            .iter()
            .any(|s| real.contains(s))
        {
            by_source.push(*rid);
        }
    }
    (by_copy, by_source)
}

/// The centre of `sources`' bounding box.
fn centre_of(doc: &Document, sources: &[EntityId]) -> Option<Vec2> {
    sources
        .iter()
        .filter_map(|id| match doc.entity(*id)?.geom {
            Geom::Point { pos } => Some(Aabb::from_point(pos)),
            Geom::Line { .. } => doc.line(*id).map(|l| Aabb::from_points(l.a, l.b)),
            Geom::Circle { .. } => doc.circle(*id).map(|c| {
                let r = Vec2::new(c.radius, c.radius);
                Aabb::from_points(c.center - r, c.center + r)
            }),
            Geom::Arc { .. } => doc.arc(*id).map(|a| a.bbox()),
            Geom::Bezier { .. } => doc.cubic(*id).map(|c| c.bbox()),
            Geom::Text { .. } => doc.text_geometry(*id)?.bbox(),
        })
        .reduce(Aabb::union)
        .map(|b| b.min.lerp(b.max, 0.5))
}

/// How an in-place transform treats the patterns it reaches.
#[derive(Debug, Default)]
struct Arranged {
    /// The centre each entity turns about, instead of the transform's own
    /// ([`PatternMode::Each`]).
    centres: BTreeMap<EntityId, Vec2>,
    /// Patterns to turn as a whole, and their kind afterwards.
    whole: Vec<RecipeId>,
}

impl Arranged {
    /// The transform of `id`.
    fn of(&self, id: EntityId, t: &Transform) -> Transform {
        let Some(c) = self.centres.get(&id) else {
            // What follows only such entities turns with them.
            return *t;
        };
        match *t {
            Transform::Rotate { angle, .. } => Transform::Rotate { center: *c, angle },
            Transform::Scale { factor, .. } => Transform::Scale { center: *c, factor },
            t => t,
        }
    }
}

/// `expr` negated, as an expression.
fn negated(expr: &str) -> String {
    let e = expr.trim();
    if let Ok(v) = e.parse::<f64>() {
        return format!("{}", -v);
    }
    match e.strip_prefix("-(").and_then(|x| x.strip_suffix(')')) {
        Some(x) => x.to_owned(),
        None => format!("-({e})"),
    }
}

/// A guide line only `recipe` uses, which may be turned with it.
fn own_guide(doc: &Document, line: EntityId, recipe: RecipeId) -> bool {
    let Some(e) = doc.entity(line) else {
        return false;
    };
    let Geom::Line { start, end } = e.geom else {
        return false;
    };
    let alone = |id: EntityId| {
        let (ents, cons) = doc.dependents(id);
        cons.is_empty()
            && ents.iter().all(|x| *x == line)
            && doc.recipes_involving(id).iter().all(|r| *r == recipe)
    };
    e.construction
        && doc.driven_by(line).is_none()
        && alone(line)
        && [start, end].into_iter().all(|p| {
            // Both directions' guides may start at one point.
            let (ents, cons) = doc.dependents(p);
            cons.is_empty()
                && ents.iter().all(|x| {
                    *x == line
                        || doc.recipe(recipe).is_some_and(|r| {
                            r.kind.references().contains(x)
                                && doc.entity(*x).is_some_and(|e| e.construction)
                        })
                })
        })
}

/// Pattern `rid`'s kind after it turns or scales by `t` as a whole. Guide
/// lines for directions that need one are added to `b`; `all` is what moves.
fn turned_kind(
    doc: &Document,
    rid: RecipeId,
    t: &Transform,
    all: &BTreeSet<EntityId>,
    b: &mut Builder<'_>,
) -> Option<RecipeKind> {
    let r = doc.recipe(rid)?;
    let RecipeKind::Linear { dir1, dir2 } = &r.kind else {
        return None; // a circular one's centre is among what moves
    };
    let mut dirs: Vec<crate::recipe::LinearDir> =
        std::iter::once(dir1).chain(dir2).cloned().collect();
    match *t {
        Transform::Scale { factor, .. } => {
            for d in &mut dirs {
                d.spacing = match d.spacing.trim().parse::<f64>() {
                    Ok(v) => format!("{}", v * factor),
                    Err(_) => format!("({}) * {factor}", d.spacing.trim()),
                };
            }
        }
        Transform::Rotate { angle, .. } => {
            let q = angle / core::f64::consts::FRAC_PI_2;
            #[allow(clippy::cast_possible_truncation)]
            let quarter = ((q - q.round()).abs() < 1e-9).then(|| (q.round() as i64).rem_euclid(4));
            let mut start = None;
            for d in &mut dirs {
                if let Axis::Line(l) = d.axis
                    && all.contains(&l)
                {
                    continue;
                }
                let was = match d.axis {
                    Axis::X => Vec2::new(1.0, 0.0),
                    Axis::Y => Vec2::new(0.0, 1.0),
                    Axis::Line(l) => {
                        let l = doc.line(l)?;
                        (l.b - l.a).normalized(f64::EPSILON)?
                    }
                };
                // A whole number of quarter turns keeps to X and Y.
                let page = match (&d.axis, quarter) {
                    (Axis::X, Some(k)) => Some(k),
                    (Axis::Y, Some(k)) => Some(k + 1),
                    _ => None,
                };
                if let Some(k) = page {
                    let k = k.rem_euclid(4);
                    d.axis = if k % 2 == 0 { Axis::X } else { Axis::Y };
                    if k >= 2 {
                        d.spacing = negated(&d.spacing);
                    }
                    continue;
                }
                // Any other direction is a construction line the user can
                // see and turn.
                let len = crate::expr::evaluate(&d.spacing, doc.parameters())
                    .ok()
                    .map(f64::abs)
                    .filter(|v| v.is_finite() && *v > SOLVER_TOL)
                    .unwrap_or(10.0);
                let from = t.point(centre_of(doc, &r.sources)?);
                let a =
                    *start.get_or_insert_with(|| b.guide(&r.sources, Geom::Point { pos: from }));
                let end = b.guide(
                    &r.sources,
                    Geom::Point {
                        pos: from + was.rotated(angle) * len,
                    },
                );
                d.axis = Axis::Line(b.guide(&r.sources, Geom::Line { start: a, end }));
            }
        }
        Transform::Move(_) | Transform::Stretch { .. } => return None,
    }
    let mut dirs = dirs.into_iter();
    let next = RecipeKind::Linear {
        dir1: dirs.next()?,
        dir2: dirs.next(),
    };
    (next != r.kind).then_some(next)
}

/// The selected entities, plus every point a selected curve is built from.
///
/// A text brings its own frame (#490): the construction baseline from its
/// anchor to its direction point, whose Horizontal constraint is then the
/// selection's own (so Rotate drops or swaps it, as for any selected line)
/// instead of a constraint holding the text in place; and, set on a path
/// (#392), the path's curves, which it follows, so they move together.
fn closure(doc: &Document, sel: &[EntityId]) -> Result<BTreeSet<EntityId>, ModifyError> {
    let mut all = BTreeSet::new();
    for &id in sel {
        let e = doc.entity(id).ok_or(ModifyError::UnknownEntity(id))?;
        all.insert(id);
        all.extend(e.geom.point_refs());
        if let Geom::Text { anchor, dir, text } = &e.geom {
            let ends = BTreeSet::from([*anchor, *dir]);
            for (lid, l) in doc.entities().iter() {
                if let Geom::Line { start, end } = l.geom
                    && l.construction
                    && BTreeSet::from([start, end]) == ends
                {
                    all.insert(lid);
                }
            }
            for &c in text.path.iter().flat_map(|p| &p.curves) {
                if let Some(curve) = doc.entity(c) {
                    all.insert(c);
                    all.extend(curve.geom.point_refs());
                }
            }
        }
    }
    if all.is_empty() {
        return Err(ModifyError::EmptySelection);
    }
    Ok(all)
}

/// Transforms the selection `sel` (curves and points) by `t`, in place or as
/// a copy.
///
/// # Errors
/// [`ModifyError::Blocked`] with the conflicting constraints when they forbid
/// the move; [`ModifyError::EmptySelection`]; [`ModifyError::BadSize`] for a
/// non-finite transform or a scale ≤ 0; [`ModifyError::UnknownEntity`];
/// [`ModifyError::Refused`] when something else forbids it (a mirrored copy
/// without its source, a locked layer).
pub fn transform(
    doc: &Document,
    sel: &[EntityId],
    t: Transform,
    copy: bool,
) -> Result<Plan, ModifyError> {
    transform_patterns(doc, sel, t, copy, PatternMode::Auto)
}

/// [`transform`], saying what Rotate and Scale do to patterns (#558).
///
/// # Errors
/// As [`transform`].
pub fn transform_patterns(
    doc: &Document,
    sel: &[EntityId],
    t: Transform,
    copy: bool,
    patterns: PatternMode,
) -> Result<Plan, ModifyError> {
    // A free X/Y scale is for references (#463); shapes keep their circles.
    if !t.valid() || matches!(t, Transform::Stretch { .. }) {
        return Err(ModifyError::BadSize);
    }
    if copy {
        Ok(copy_plan(doc, &closure(doc, sel)?, t))
    } else {
        let (real, _) = movable(doc, sel)?;
        let mut all = closure(doc, &real)?;
        let mut arranged = Arranged::default();
        let (by_copy, by_source) = patterns_in(doc, sel);
        let whole = match patterns {
            PatternMode::Auto => by_copy,
            PatternMode::Whole => [by_copy, by_source].concat(),
            PatternMode::Each => {
                // Moving is the same either way.
                for rid in by_copy.into_iter().chain(by_source) {
                    let Some(r) = doc.recipe(rid) else { continue };
                    if let Some(c) = centre_of(doc, &r.sources) {
                        for s in crate::recipe::closure(doc, &r.sources) {
                            arranged.centres.entry(s).or_insert(c);
                        }
                    }
                }
                Vec::new()
            }
        };
        for rid in &whole {
            let Some(r) = doc.recipe(*rid) else { continue };
            // What the arrangement hangs on goes with it.
            let mut with: Vec<EntityId> = Vec::new();
            match &r.kind {
                RecipeKind::Circular { centre, .. } => with.push(*centre),
                RecipeKind::AlongPath { curves, .. } => with.extend(curves.iter().copied()),
                RecipeKind::Linear { dir1, dir2 } if matches!(t, Transform::Rotate { .. }) => {
                    for d in std::iter::once(dir1).chain(dir2) {
                        if let Axis::Line(l) = d.axis
                            && own_guide(doc, l, *rid)
                        {
                            with.push(l);
                        }
                    }
                }
                _ => {}
            }
            for id in with {
                if doc.driven_by(id).is_none()
                    && let Some(e) = doc.entity(id)
                {
                    all.insert(id);
                    all.extend(e.geom.point_refs());
                }
            }
        }
        arranged.whole = whole;
        in_place(doc, &all, t, &arranged)
    }
}

/// Geometry moved by `t`; a circle's radius scaled.
fn moved(doc: &Document, id: EntityId, t: &Transform) -> Option<Geom> {
    match doc.entity(id)?.geom {
        Geom::Point { pos } => Some(Geom::Point { pos: t.point(pos) }),
        Geom::Circle { center, radius } => Some(Geom::Circle {
            center,
            radius: t.length(radius),
        }),
        _ => None,
    }
}

/// Why a scratch edit was refused, as the user sees it.
#[allow(clippy::needless_pass_by_value)] // for map_err
fn refused(e: crate::error::DocError) -> ModifyError {
    ModifyError::Refused(e.to_string())
}

/// `start` with the selection `all` moved by `t` and pinned there, and
/// `followers` started there too (not pinned), solved.
fn pin(
    doc: &Document,
    start: &Editor,
    all: &BTreeSet<EntityId>,
    followers: &BTreeSet<EntityId>,
    t: &Transform,
    arranged: &Arranged,
) -> Result<Sketcher, ModifyError> {
    // What follows entities that all turn about one other centre (a
    // polygon's construction circle) starts there too.
    let mut centres = arranged.centres.values();
    let first = centres.next().copied();
    let shared = first.filter(|c| {
        centres.all(|x| x == c) && all.iter().all(|a| arranged.centres.contains_key(a))
    });
    let of = |id: EntityId| match (shared, all.contains(&id), all.iter().next()) {
        (Some(_), false, Some(any)) => arranged.of(*any, t),
        _ => arranged.of(id, t),
    };
    let mut cmds: Vec<Command> = all
        .iter()
        .chain(followers)
        .filter_map(|&id| moved(doc, id, &of(id)).map(|geom| Command::ModifyEntity { id, geom }))
        .collect();
    for &id in all {
        match doc.entity(id).map(|e| &e.geom) {
            Some(Geom::Point { .. }) => cmds.push(Command::AddConstraint {
                constraint: Constraint::Fix { point: id },
            }),
            Some(Geom::Circle { radius, .. }) => cmds.push(Command::AddConstraint {
                constraint: Constraint::Radius {
                    curve: id,
                    dim: crate::constraint::Dimension::driving(t.length(*radius)),
                },
            }),
            _ => {}
        }
    }
    let mut ed = Editor::new(start.document().clone());
    ed.apply(&Command::Compound {
        label: "pin".to_owned(),
        commands: cmds,
    })
    .map_err(refused)?;
    Ok(Sketcher::planning(ed.into_document()))
}

/// What constraints tie to the selection `all`, directly or through one
/// another: the points and circles that are free to follow it.
fn tied(doc: &Document, all: &BTreeSet<EntityId>) -> BTreeSet<EntityId> {
    let driven = doc.driven_entities();
    let with_points = |id: EntityId| {
        std::iter::once(id).chain(doc.entity(id).map_or(Vec::new(), |e| e.geom.point_refs()))
    };
    let held: BTreeSet<EntityId> = doc
        .constraints()
        .values()
        .filter_map(|c| match c {
            Constraint::Fix { point } => Some(*point),
            _ => None,
        })
        .collect();
    let mut seen = all.clone();
    loop {
        let before = seen.len();
        for c in doc.constraints().values() {
            let refs = c.references();
            if refs.iter().any(|r| seen.contains(r)) {
                seen.extend(refs.into_iter().flat_map(with_points));
            }
        }
        if seen.len() == before {
            break;
        }
    }
    seen.into_iter()
        .filter(|id| {
            !all.contains(id)
                && !held.contains(id)
                && !driven.contains_key(id)
                && matches!(
                    doc.entity(*id).map(|e| &e.geom),
                    Some(Geom::Point { .. } | Geom::Circle { .. })
                )
        })
        .collect()
}

/// What holds the selection, when the pinned solve `sk` failed: the
/// conflicting constraints, else the ones tying it to the rest. Never an
/// empty list (#537).
fn blocked(
    doc: &Document,
    sk: &Sketcher,
    all: &BTreeSet<EntityId>,
    first_temp: u64,
) -> ModifyError {
    let mut named: Vec<ConstraintId> = sk
        .state()
        .conflicts
        .iter()
        .flat_map(|g| g.constraints.iter().copied())
        .filter(|c| c.get() < first_temp)
        .collect();
    if named.is_empty() {
        named = doc
            .constraints()
            .iter()
            .filter(|(_, c)| {
                let refs = c.references();
                refs.iter().any(|r| all.contains(r)) && refs.iter().any(|r| !all.contains(r))
            })
            .map(|(id, _)| *id)
            .collect();
    }
    named.sort_unstable();
    named.dedup();
    if named.is_empty() {
        ModifyError::Refused(
            "The sketch's other constraints can't be solved, so nothing was moved: \
             fix the ones marked in red first"
                .to_owned(),
        )
    } else {
        ModifyError::Blocked(named)
    }
}

fn in_place(
    doc: &Document,
    all: &BTreeSet<EntityId>,
    t: Transform,
    arranged: &Arranged,
) -> Result<Plan, ModifyError> {
    // A fix holds a point where it is, so it forbids moving that point.
    let fixed: Vec<ConstraintId> = doc
        .constraints()
        .iter()
        .filter(|(_, c)| match c {
            Constraint::Fix { point } => {
                all.contains(point)
                    && doc
                        .point_pos(*point)
                        .is_some_and(|p| arranged.of(*point, &t).point(p).distance(p) > SOLVER_TOL)
            }
            _ => false,
        })
        .map(|(id, _)| *id)
        .collect();
    if !fixed.is_empty() {
        return Err(ModifyError::Blocked(fixed));
    }
    // Constraints wholly inside the selection that the transform itself
    // changes (#219): a rotation turns or breaks horizontal / vertical ones,
    // a scale scales dimensions. These go first, in the same command.
    let (adjust, dropped) = adjusted(doc, all, &t);
    // Scratch: move the selection, pin it, solve.
    let mut ed = Editor::new(doc.clone());
    if !adjust.is_empty() {
        ed.apply(&Command::Compound {
            label: "adjust".to_owned(),
            commands: adjust.clone(),
        })
        .map_err(refused)?;
    }
    // Constraints added from here on are scratch pins, not the user's.
    let first_temp = ed.document().next_id();
    let pinned = |start: &Editor, followers: &BTreeSet<EntityId>| {
        pin(doc, start, all, followers, &t, arranged)
    };
    let mut sk = pinned(&ed, &BTreeSet::new())?;
    let solved = |sk: &Sketcher| sk.state().converged && sk.state().conflicts.is_empty();
    if !solved(&sk) {
        // What constraints tie to the selection starts too far behind for
        // the solver to find (a far move of a polygon whose construction
        // circle isn't selected): start it where the selection goes (#537).
        let followers = tied(doc, all);
        if !followers.is_empty() {
            let again = pinned(&ed, &followers)?;
            if solved(&again) {
                sk = again;
            }
        }
    }
    if !solved(&sk) {
        return Err(blocked(doc, &sk, all, first_temp));
    }
    // Write the solved positions (selection at its targets, followers where
    // the solve put them).
    let solved = sk.document();
    let mut b = Builder::new(doc, *all.iter().next().ok_or(ModifyError::EmptySelection)?);
    // Guide lines first: their IDs are predicted, and `adjust` takes some.
    let kinds: Vec<(RecipeId, RecipeKind)> = arranged
        .whole
        .iter()
        .filter_map(|rid| Some((*rid, turned_kind(doc, *rid, &t, all, &mut b)?)))
        .collect();
    b.commands.extend(
        kinds
            .into_iter()
            .map(|(id, kind)| Command::EditRecipe { id, kind }),
    );
    b.commands.extend(adjust);
    // Recipe copies can't be written; they follow when their sources are
    // (#537).
    let driven = doc.driven_entities();
    for (id, e) in doc.entities().iter() {
        let Some(now) = solved.entity(id).filter(|_| !driven.contains_key(&id)) else {
            continue;
        };
        let changed = match (&e.geom, &now.geom) {
            (Geom::Point { pos: a }, Geom::Point { pos: b }) => a.distance(*b) > 0.0,
            (Geom::Circle { radius: a, .. }, Geom::Circle { radius: b, .. }) => a != b,
            _ => false,
        };
        if changed {
            b.commands.push(Command::ModifyEntity {
                id,
                geom: now.geom.clone(),
            });
        }
    }
    // Rotate with shape (#436, ADR 0019 decision 1): a gradient or halftone
    // fill on a region whose curves all turn turns with them, in the same
    // step.
    if let Transform::Rotate { angle, .. } = t {
        for (key, fill) in doc.region_fills() {
            let mut next = fill.clone();
            if !next.turn_with_shape(|a, _| *a = crate::image::wrap_angle(*a + angle)) {
                continue;
            }
            // (A key may name its layer too, #459.)
            let curves = key.bounds.iter().map(|e| EntityId::new(*e));
            if curves
                .filter(|e| doc.entity(*e).is_some())
                .all(|e| all.contains(&e))
            {
                b.commands.push(Command::SetRegionFill {
                    regions: vec![key.clone()],
                    fill: Some(next),
                });
            }
        }
    }
    Ok(b.finish(t.label(false), dropped))
}

/// A rotation by a whole number of quarter turns: `Some(true)` for an odd
/// number (horizontal becomes vertical), `Some(false)` for an even one.
fn quarter_turns(angle: f64) -> Option<bool> {
    let q = angle / core::f64::consts::FRAC_PI_2;
    let n = q.round();
    // An angle tolerance of the solver's order: a typed 90° is exact.
    ((q - n).abs() < 1e-9).then(|| (n as i64).rem_euclid(2) == 1)
}

/// Commands that keep the selection's own constraints true after `t`, and
/// the constraints they remove, for the UI to name (SPEC §4 rule 5).
///
/// - Rotate by an odd number of quarter turns: horizontal and vertical swap;
///   by any other angle but a half turn they can no longer hold and go,
///   together with horizontal / vertical distances.
/// - Scale: driving dimensions (not angles, not expressions) scale with it,
///   as Fusion's Sketch Scale does.
///
/// Constraints a recipe owns are left alone: the recipe re-derives them.
fn adjusted(
    doc: &Document,
    all: &BTreeSet<EntityId>,
    t: &Transform,
) -> (Vec<Command>, Vec<ConstraintId>) {
    let mut cmds = Vec::new();
    let mut dropped = Vec::new();
    for (&id, c) in doc.constraints() {
        if doc.constraint_owner(id).is_some() || !c.references().iter().all(|r| all.contains(r)) {
            continue;
        }
        match *t {
            // Refused before this point (shapes never stretch).
            Transform::Move(_) | Transform::Stretch { .. } => {}
            Transform::Rotate { angle, .. } => {
                let turns = quarter_turns(angle);
                let swapped = match (c, turns) {
                    (_, Some(false)) => continue,
                    (Constraint::Horizontal { line }, Some(true)) => {
                        Some(Constraint::Vertical { line: *line })
                    }
                    (Constraint::Vertical { line }, Some(true)) => {
                        Some(Constraint::Horizontal { line: *line })
                    }
                    (
                        Constraint::Horizontal { .. }
                        | Constraint::Vertical { .. }
                        | Constraint::HorizontalDistance { .. }
                        | Constraint::VerticalDistance { .. },
                        _,
                    ) => None,
                    _ => continue,
                };
                cmds.push(Command::RemoveConstraint { id });
                match swapped {
                    Some(constraint) => cmds.push(Command::AddConstraint { constraint }),
                    None => dropped.push(id),
                }
            }
            Transform::Scale { factor, .. } => {
                if matches!(c, Constraint::Angle { .. }) || doc.dimension_expr(id).is_some() {
                    continue;
                }
                if let Some(dim) = c.dimension()
                    && !dim.driven
                {
                    cmds.push(Command::SetDimension {
                        id,
                        value: dim.value * factor,
                    });
                }
            }
        }
    }
    (cmds, dropped)
}

/// Constraints that still hold on a transformed copy, adjusted to it.
fn copied(c: &Constraint, t: &Transform) -> Option<Constraint> {
    let mut c = c.clone();
    if matches!(t, Transform::Rotate { .. })
        && matches!(
            c,
            Constraint::Horizontal { .. }
                | Constraint::Vertical { .. }
                | Constraint::HorizontalDistance { .. }
                | Constraint::VerticalDistance { .. }
        )
    {
        return None;
    }
    if !matches!(c, Constraint::Angle { .. })
        && let Some(dim) = c.dimension_mut()
    {
        dim.value = t.length(dim.value);
    }
    Some(c)
}

fn copy_plan(doc: &Document, all: &BTreeSet<EntityId>, t: Transform) -> Plan {
    let first = *all.iter().next().unwrap_or(&EntityId::new(0));
    let mut b = Builder::new(doc, first);
    let mut map: BTreeMap<EntityId, EntityId> = BTreeMap::new();
    // Points first, so curves can refer to their copies.
    for &id in all {
        if let Some(Geom::Point { pos }) = doc.entity(id).map(|e| &e.geom) {
            let n = b.add_like(id, Geom::Point { pos: t.point(*pos) });
            map.insert(id, n);
        }
    }
    let m = |p: &EntityId, map: &BTreeMap<EntityId, EntityId>| *map.get(p).unwrap_or(p);
    for &id in all {
        let geom = match doc.entity(id).map(|e| e.geom.clone()) {
            Some(Geom::Line { start, end }) => Geom::Line {
                start: m(&start, &map),
                end: m(&end, &map),
            },
            Some(Geom::Circle { center, radius }) => Geom::Circle {
                center: m(&center, &map),
                radius: t.length(radius),
            },
            Some(Geom::Arc { center, start, end }) => Geom::Arc {
                center: m(&center, &map),
                start: m(&start, &map),
                end: m(&end, &map),
            },
            Some(Geom::Bezier {
                start,
                start_ctrl,
                end_ctrl,
                end,
            }) => Geom::Bezier {
                start: m(&start, &map),
                start_ctrl: m(&start_ctrl, &map),
                end_ctrl: m(&end_ctrl, &map),
                end: m(&end, &map),
            },
            _ => continue,
        };
        let n = b.add_like(id, geom);
        map.insert(id, n);
    }
    for c in doc.constraints().values() {
        if c.references().iter().all(|r| all.contains(r))
            && let Some(mut k) = copied(c, &t)
        {
            for (from, to) in &map {
                k = retarget(&k, *from, *to);
            }
            b.constrain(k);
        }
    }
    b.finish(t.label(true), Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constraint::Dimension;
    use crate::testutil::{add, line, pt};
    use core::f64::consts::FRAC_PI_2;

    fn v(x: f64, y: f64) -> Vec2 {
        Vec2::new(x, y)
    }

    fn con(d: &mut Document, c: Constraint) -> ConstraintId {
        let id = ConstraintId::new(d.alloc_id().unwrap());
        d.constraints.insert(id, c);
        id
    }

    #[test]
    fn move_pulls_connected_geometry_along() {
        // Two lines joined at (10,0); move the first by (0,5).
        let mut d = Document::new();
        let (a, b, c) = (
            pt(&mut d, 0.0, 0.0),
            pt(&mut d, 10.0, 0.0),
            pt(&mut d, 20.0, 0.0),
        );
        let l1 = line(&mut d, a, b);
        let l2 = line(&mut d, b, c);
        let plan = transform(&d, &[l1], Transform::Move(v(0.0, 5.0)), false).unwrap();
        let mut sk = Sketcher::new(d);
        sk.apply(&plan.command).unwrap();
        let doc = sk.document();
        assert!(doc.line(l1).unwrap().a.approx_eq(v(0.0, 5.0), 1e-6));
        // The shared point moved with it; the far end stayed.
        assert!(doc.line(l2).unwrap().a.approx_eq(v(10.0, 5.0), 1e-6));
        assert!(doc.line(l2).unwrap().b.approx_eq(v(20.0, 0.0), 1e-6));
        // One undo step restores everything.
        sk.undo().unwrap();
        assert!(
            sk.document()
                .line(l1)
                .unwrap()
                .a
                .approx_eq(v(0.0, 0.0), 1e-9)
        );
    }

    #[test]
    fn a_fixed_point_blocks_and_is_named() {
        let mut d = Document::new();
        let (a, b) = (pt(&mut d, 0.0, 0.0), pt(&mut d, 10.0, 0.0));
        let l = line(&mut d, a, b);
        let fix = con(&mut d, Constraint::Fix { point: a });
        let r = transform(&d, &[l], Transform::Move(v(1.0, 0.0)), false);
        assert_eq!(r, Err(ModifyError::Blocked(vec![fix])));
        // A copy is not blocked, and copies the fix to the copy.
        let plan = transform(&d, &[l], Transform::Move(v(0.0, 3.0)), true).unwrap();
        let mut sk = Sketcher::new(d);
        sk.apply(&plan.command).unwrap();
        let fixes = sk
            .document()
            .constraints()
            .values()
            .filter(|c| matches!(c, Constraint::Fix { .. }))
            .count();
        assert_eq!(fixes, 2);
    }

    /// The four lines of a 2-point rectangle as the Rectangle tool makes it:
    /// shared corners, top and bottom horizontal, sides vertical.
    fn rectangle(d: &mut Document) -> ([EntityId; 4], [ConstraintId; 4]) {
        let p = [
            pt(d, 0.0, 0.0),
            pt(d, 20.0, 0.0),
            pt(d, 20.0, 10.0),
            pt(d, 0.0, 10.0),
        ];
        let l = [
            line(d, p[0], p[1]),
            line(d, p[1], p[2]),
            line(d, p[2], p[3]),
            line(d, p[3], p[0]),
        ];
        let c = [
            con(d, Constraint::Horizontal { line: l[0] }),
            con(d, Constraint::Vertical { line: l[1] }),
            con(d, Constraint::Horizontal { line: l[2] }),
            con(d, Constraint::Vertical { line: l[3] }),
        ];
        (l, c)
    }

    /// Regression (#219): rotating a rectangle in place was always refused,
    /// because its own horizontal / vertical constraints held it. They are
    /// dropped (and reported) by a free angle, in the same undo step.
    #[test]
    fn rotating_a_rectangle_drops_its_own_horizontal_and_vertical() {
        let mut d = Document::new();
        let (l, hv) = rectangle(&mut d);
        let rot = Transform::Rotate {
            center: v(10.0, 5.0),
            angle: 30f64.to_radians(),
        };
        let plan = transform(&d, &l, rot, false).expect("rotate is allowed");
        let mut want = hv.to_vec();
        want.sort_unstable();
        assert_eq!(plan.dropped, want);
        let mut sk = Sketcher::new(d);
        sk.apply(&plan.command).unwrap();
        assert!(sk.state().converged);
        let bottom = sk.document().line(l[0]).unwrap();
        let dir = bottom.b - bottom.a;
        assert!((dir.y.atan2(dir.x) - 30f64.to_radians()).abs() < 1e-6);
        assert!((dir.length() - 20.0).abs() < 1e-6);
        assert!(sk.document().constraints().is_empty());
        // One undo step brings the rectangle and its constraints back.
        sk.undo().unwrap();
        assert_eq!(sk.document().constraints().len(), 4);
        assert!(
            sk.document()
                .line(l[0])
                .unwrap()
                .b
                .approx_eq(v(20.0, 0.0), 1e-9)
        );
    }

    #[test]
    fn a_quarter_turn_swaps_horizontal_and_vertical() {
        let mut d = Document::new();
        let (l, _) = rectangle(&mut d);
        let rot = Transform::Rotate {
            center: v(0.0, 0.0),
            angle: FRAC_PI_2,
        };
        let plan = transform(&d, &l, rot, false).unwrap();
        assert!(plan.dropped.is_empty());
        let mut sk = Sketcher::new(d);
        sk.apply(&plan.command).unwrap();
        let doc = sk.document();
        assert!(doc.line(l[0]).unwrap().b.approx_eq(v(0.0, 20.0), 1e-6));
        let vertical = |line| {
            doc.constraints()
                .values()
                .any(|c| *c == Constraint::Vertical { line })
        };
        assert!(vertical(l[0]) && vertical(l[2]));
        assert_eq!(doc.constraints().len(), 4);
        // A half turn keeps them as they are.
        let half = Transform::Rotate {
            center: v(0.0, 0.0),
            angle: core::f64::consts::PI,
        };
        let plan = transform(doc, &l, half, false).unwrap();
        assert!(plan.dropped.is_empty());
    }

    #[test]
    fn rotate_is_blocked_by_outside_constraints_and_copies_without_hv() {
        let mut d = Document::new();
        let (a, b) = (pt(&mut d, 0.0, 0.0), pt(&mut d, 10.0, 0.0));
        let l = line(&mut d, a, b);
        // A fixed line elsewhere, parallel to this one, holds it.
        let (c, e) = (pt(&mut d, 0.0, 5.0), pt(&mut d, 10.0, 5.0));
        let other = line(&mut d, c, e);
        con(&mut d, Constraint::Fix { point: c });
        con(&mut d, Constraint::Fix { point: e });
        let par = con(&mut d, Constraint::Parallel { a: l, b: other });
        let rot = Transform::Rotate {
            center: v(0.0, 0.0),
            angle: 0.3,
        };
        assert!(matches!(
            transform(&d, &[l], rot, false),
            Err(ModifyError::Blocked(cs)) if cs.contains(&par)
        ));
        // A copy of a horizontal line rotated a quarter turn has no
        // horizontal constraint.
        let mut d = Document::new();
        let (a, b) = (pt(&mut d, 0.0, 0.0), pt(&mut d, 10.0, 0.0));
        let l = line(&mut d, a, b);
        con(&mut d, Constraint::Horizontal { line: l });
        let rot = Transform::Rotate {
            center: v(0.0, 0.0),
            angle: FRAC_PI_2,
        };
        let plan = transform(&d, &[l], rot, true).unwrap();
        let mut sk = Sketcher::new(d);
        let applied = sk.apply(&plan.command).unwrap();
        let copy = applied.entities.last().copied().unwrap();
        let cl = sk.document().line(copy).unwrap();
        assert!(cl.b.approx_eq(v(0.0, 10.0), 1e-6));
        assert_eq!(sk.document().constraints().len(), 1);
    }

    #[test]
    fn scale_scales_radii_and_dimensions() {
        let mut d = Document::new();
        let c0 = pt(&mut d, 10.0, 0.0);
        let circ = add(
            &mut d,
            Geom::Circle {
                center: c0,
                radius: 2.0,
            },
        );
        let s = Transform::Scale {
            center: v(0.0, 0.0),
            factor: 2.0,
        };
        let plan = transform(&d, &[circ], s, false).unwrap();
        let mut sk = Sketcher::new(d.clone());
        sk.apply(&plan.command).unwrap();
        let c = sk.document().circle(circ).unwrap();
        assert!(c.center.approx_eq(v(20.0, 0.0), 1e-6) && (c.radius - 4.0).abs() < 1e-6);
        // A radius dimension scales with it, in place and on a copy.
        con(
            &mut d,
            Constraint::Radius {
                curve: circ,
                dim: Dimension::driving(2.0),
            },
        );
        let radius_is = |doc: &Document, r: f64| {
            doc.constraints().values().any(|c| {
                matches!(
                    c,
                    Constraint::Radius { dim, .. } if (dim.value - r).abs() < 1e-12
                )
            })
        };
        let plan = transform(&d, &[circ], s, false).unwrap();
        let mut sk = Sketcher::new(d.clone());
        sk.apply(&plan.command).unwrap();
        assert!(radius_is(sk.document(), 4.0));
        assert!((sk.document().circle(circ).unwrap().radius - 4.0).abs() < 1e-6);
        let plan = transform(&d, &[circ], s, true).unwrap();
        let mut sk = Sketcher::new(d);
        sk.apply(&plan.command).unwrap();
        assert!(radius_is(sk.document(), 4.0) && radius_is(sk.document(), 2.0));
    }

    #[test]
    fn bad_input() {
        let d = Document::new();
        assert_eq!(
            transform(&d, &[], Transform::Move(v(1.0, 0.0)), false),
            Err(ModifyError::EmptySelection)
        );
        assert_eq!(
            transform(
                &d,
                &[],
                Transform::Scale {
                    center: v(0.0, 0.0),
                    factor: 0.0
                },
                false
            ),
            Err(ModifyError::BadSize)
        );
    }

    /// Text as the Text tool places it (#180): anchor, direction point, a
    /// construction baseline held Horizontal, and the text.
    fn placed_text(d: &mut Document) -> (EntityId, EntityId, ConstraintId) {
        use crate::text::TextData;
        use locus_text::{Align, BundledFont, BundledProvider, FontRef};
        let (anchor, dir) = (pt(d, 5.0, 5.0), pt(d, 25.0, 5.0));
        let base = add(
            d,
            Geom::Line {
                start: anchor,
                end: dir,
            },
        );
        if let Some(e) = d.entities.get_mut(base) {
            e.construction = true;
        }
        let h = con(d, Constraint::Horizontal { line: base });
        let text = TextData::new(
            "Locus",
            FontRef::bundled(BundledFont::HersheySans),
            6.0,
            Align::Left,
            1.0,
            &BundledProvider,
        )
        .unwrap();
        let t = add(
            d,
            Geom::Text {
                anchor,
                dir,
                text: Box::new(text),
            },
        );
        (t, anchor, h)
    }

    /// #490: Rotate, Move and Scale work on placed text; Rotate drops (or,
    /// by a quarter turn, swaps) the text's own Horizontal baseline.
    #[test]
    fn text_rotates_moves_and_scales_with_its_own_baseline() {
        let mut d = Document::new();
        let (t, anchor, h) = placed_text(&mut d);
        let turn = Transform::Rotate {
            center: v(5.0, 5.0),
            angle: 0.5,
        };
        let plan = transform(&d, &[t], turn, false).unwrap();
        assert_eq!(
            plan.dropped,
            vec![h],
            "the baseline's Horizontal goes, named"
        );
        let mut sk = Sketcher::new(d.clone());
        sk.apply(&plan.command).unwrap();
        let (a, b) = match sk.document().entity(t).unwrap().geom {
            Geom::Text { anchor, dir, .. } => (anchor, dir),
            _ => unreachable!(),
        };
        let (pa, pb) = (
            sk.document().point_pos(a).unwrap(),
            sk.document().point_pos(b).unwrap(),
        );
        assert!(
            ((pb - pa).y.atan2((pb - pa).x) - 0.5).abs() < 1e-6,
            "turned 0.5 rad"
        );
        // A quarter turn keeps the constraint, now Vertical.
        let quarter = Transform::Rotate {
            center: v(5.0, 5.0),
            angle: FRAC_PI_2,
        };
        let plan = transform(&d, &[t], quarter, false).unwrap();
        assert!(plan.dropped.is_empty());
        let mut sk = Sketcher::new(d.clone());
        sk.apply(&plan.command).unwrap();
        assert!(
            sk.document()
                .constraints()
                .values()
                .any(|c| matches!(c, Constraint::Vertical { .. }))
        );
        // Move and Scale were never blocked; they still aren't.
        for t2 in [
            Transform::Move(v(3.0, -2.0)),
            Transform::Scale {
                center: v(0.0, 0.0),
                factor: 2.0,
            },
        ] {
            let plan = transform(&d, &[t], t2, false).unwrap();
            let mut sk = Sketcher::new(d.clone());
            sk.apply(&plan.command).unwrap();
            assert!(
                sk.document()
                    .point_pos(anchor)
                    .unwrap()
                    .distance(t2.point(v(5.0, 5.0)))
                    < 1e-6
            );
        }
        // A constraint the user added that ties the text to other geometry
        // still blocks, and is named.
        let fix = con(&mut d, Constraint::Fix { point: anchor });
        let elsewhere = Transform::Rotate {
            center: v(0.0, 0.0),
            angle: 0.5,
        };
        assert_eq!(
            transform(&d, &[t], elsewhere, false),
            Err(ModifyError::Blocked(vec![fix]))
        );
    }

    /// #490 with #392: text set on a path moves and turns with its path.
    #[test]
    fn text_on_a_path_moves_with_its_path() {
        let mut d = Document::new();
        let (t, _, _) = placed_text(&mut d);
        let (p0, p1) = (pt(&mut d, 0.0, 20.0), pt(&mut d, 40.0, 20.0));
        let path = line(&mut d, p0, p1);
        if let Some(Geom::Text { text, .. }) = d.entities.get_mut(t).map(|e| &mut e.geom) {
            text.path = Some(Box::new(crate::path_text::TextPath::new(vec![path])));
        }
        let plan = transform(&d, &[t], Transform::Move(v(0.0, 7.0)), false).unwrap();
        let mut sk = Sketcher::new(d);
        sk.apply(&plan.command).unwrap();
        assert!(sk.document().point_pos(p0).unwrap().distance(v(0.0, 27.0)) < 1e-6);
    }

    /// The owner's hexagon pattern in little: an octagon held on a
    /// construction circle by PointOnCurve and Equal, patterned 3 × 2.
    /// Returns the sketch, the octagon's lines, and the copies.
    fn octagon_pattern() -> (Sketcher, Vec<EntityId>, Vec<EntityId>) {
        use crate::recipe::{Axis, LinearDir};
        let mut d = Document::new();
        let o = pt(&mut d, 0.0, 0.0);
        let circle = add(
            &mut d,
            Geom::Circle {
                center: o,
                radius: 5.0,
            },
        );
        let p: Vec<_> = (0..8)
            .map(|i| {
                let a = f64::from(i) * core::f64::consts::FRAC_PI_4;
                pt(&mut d, 5.0 * a.cos(), 5.0 * a.sin())
            })
            .collect();
        let l: Vec<_> = (0..8).map(|i| line(&mut d, p[i], p[(i + 1) % 8])).collect();
        for q in &p {
            con(
                &mut d,
                Constraint::PointOnCurve {
                    point: *q,
                    curve: circle,
                },
            );
        }
        for w in l.windows(2) {
            con(&mut d, Constraint::Equal { a: w[0], b: w[1] });
        }
        con(
            &mut d,
            Constraint::Radius {
                curve: circle,
                dim: Dimension::driving(5.0),
            },
        );
        let dir = |axis, count: &str| LinearDir {
            axis,
            count: count.to_owned(),
            spacing: "12".to_owned(),
            symmetric: false,
        };
        let mut sk = Sketcher::new(d);
        sk.apply(&Command::AddRecipe {
            kind: RecipeKind::Linear {
                dir1: dir(Axis::X, "3"),
                dir2: Some(dir(Axis::Y, "2")),
            },
            sources: l.clone(),
        })
        .unwrap();
        let copies: Vec<_> = sk
            .document()
            .driven_entities()
            .into_keys()
            .filter(|id| sk.document().line(*id).is_some())
            .collect();
        assert_eq!(copies.len(), 5 * 8);
        (sk, l, copies)
    }

    /// The lines of the source and every copy, as `a` and `b` points.
    fn lines(sk: &Sketcher, ids: &[EntityId]) -> Vec<(Vec2, Vec2)> {
        ids.iter()
            .map(|id| sk.document().line(*id).map(|l| (l.a, l.b)).unwrap())
            .collect()
    }

    /// An octagon pattern as `kind` makes it, with its source and copies.
    fn patterned(kind: impl Fn(&mut Sketcher) -> RecipeKind) -> (Sketcher, Vec<EntityId>, usize) {
        let mut d = Document::new();
        let o = pt(&mut d, 0.0, 0.0);
        let circle = add(
            &mut d,
            Geom::Circle {
                center: o,
                radius: 5.0,
            },
        );
        if let Some(e) = d.entities.get_mut(circle) {
            e.construction = true;
        }
        let p: Vec<_> = (0..8)
            .map(|i| {
                let a = 0.3 + f64::from(i) * core::f64::consts::FRAC_PI_4;
                pt(&mut d, 5.0 * a.cos(), 5.0 * a.sin())
            })
            .collect();
        let l: Vec<_> = (0..8).map(|i| line(&mut d, p[i], p[(i + 1) % 8])).collect();
        for q in &p {
            con(
                &mut d,
                Constraint::PointOnCurve {
                    point: *q,
                    curve: circle,
                },
            );
        }
        let mut sk = Sketcher::new(d);
        let kind = kind(&mut sk);
        sk.apply(&Command::AddRecipe {
            kind,
            sources: l.clone(),
        })
        .unwrap();
        let copies: Vec<_> = sk
            .document()
            .driven_entities()
            .into_keys()
            .filter(|id| sk.document().line(*id).is_some())
            .collect();
        let n = l.len();
        (sk, l.into_iter().chain(copies).collect(), n)
    }

    fn linear(second: bool) -> RecipeKind {
        use crate::recipe::LinearDir;
        let dir = |axis, count: &str, spacing: &str| LinearDir {
            axis,
            count: count.to_owned(),
            spacing: spacing.to_owned(),
            symmetric: false,
        };
        RecipeKind::Linear {
            dir1: dir(Axis::X, "4", "12"),
            dir2: second.then(|| dir(Axis::Y, "3", "-11")),
        }
    }

    fn circular(sk: &mut Sketcher, rotate: bool) -> RecipeKind {
        let centre = sk
            .apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                geom: Geom::Point { pos: v(30.0, 4.0) },
                style: Default::default(),
            })
            .unwrap()
            .entities[0];
        RecipeKind::Circular {
            centre,
            count: "5".to_owned(),
            angle: "360".to_owned(),
            symmetric: false,
            rotate,
        }
    }

    /// Every kind of pattern, for #558's tests.
    fn kinds() -> Vec<(Sketcher, Vec<EntityId>, usize)> {
        vec![
            patterned(|_| linear(false)),
            patterned(|_| linear(true)),
            patterned(|sk| circular(sk, true)),
            patterned(|sk| circular(sk, false)),
        ]
    }

    /// #558: Whole pattern turns every copy about the pivot as one rigid
    /// object, at any angle and pivot, twice over, and undoes in one step.
    #[test]
    fn a_whole_pattern_turns_rigidly() {
        for (n, (mut sk, ids, _)) in kinds().into_iter().enumerate() {
            let start = lines(&sk, &ids);
            for (center, deg) in [
                (v(18.0, -11.0), 30.0),
                (v(18.0, -11.0), -12.5),
                (v(-40.0, 7.0), 90.0),
                (v(0.0, 0.0), 180.0),
            ] {
                let t = Transform::Rotate {
                    center,
                    angle: f64::to_radians(deg),
                };
                let before = lines(&sk, &ids);
                // A copy alone stands for the pattern; so does all of it.
                for sel in [&ids[..], &ids[ids.len() - 1..]] {
                    let plan = transform(sk.document(), sel, t, false)
                        .unwrap_or_else(|e| panic!("{n} {deg}: {e:?}"));
                    sk.apply(&plan.command).unwrap();
                    for (now, was) in lines(&sk, &ids).iter().zip(&before) {
                        let d = now.0.distance(t.point(was.0)) + now.1.distance(t.point(was.1));
                        assert!(d < 1e-4, "{n} {deg}: {now:?} {was:?}");
                    }
                    if sel.len() == ids.len() {
                        sk.undo().unwrap();
                    }
                }
                let text = crate::file::save(sk.document()).unwrap();
                let back = Sketcher::new(crate::file::load(&text).unwrap());
                for (a, b) in lines(&back, &ids).iter().zip(lines(&sk, &ids)) {
                    assert!(a.0.distance(b.0) < 1e-6);
                }
            }
            for _ in 0..4 {
                sk.undo().unwrap();
            }
            for (a, b) in lines(&sk, &ids).iter().zip(&start) {
                assert!(a.0.distance(b.0) < 1e-9, "{n}");
            }
            // Turned twice by odd angles, it has one guide line each way.
            for _ in 0..2 {
                let t = Transform::Rotate {
                    center: v(5.0, 5.0),
                    angle: 0.3,
                };
                let plan = transform(sk.document(), &ids, t, false).unwrap();
                sk.apply(&plan.command).unwrap();
            }
            let guides = sk
                .document()
                .entities()
                .iter()
                .filter(|(i, e)| e.construction && sk.document().line(*i).is_some())
                .count();
            assert!(guides <= 2, "{n}: {guides}");
        }
    }

    /// Regression (#558): Each shape turns every copy in place; nothing
    /// moves sideways. (The pivot was the whole selection's centre, so the
    /// source swung round it and took the arrangement along.)
    #[test]
    fn each_shape_turns_in_place() {
        for (n, (mut sk, ids, per)) in kinds().into_iter().enumerate() {
            let middle = |ls: &[(Vec2, Vec2)]| {
                ls.iter().fold(Vec2::ZERO, |a, l| a + l.0) * (1.0 / ls.len() as f64)
            };
            let before = lines(&sk, &ids);
            let t = Transform::Rotate {
                center: v(200.0, -90.0),
                angle: 0.4,
            };
            let plan =
                transform_patterns(sk.document(), &ids, t, false, PatternMode::Each).unwrap();
            sk.apply(&plan.command).unwrap();
            let now = lines(&sk, &ids);
            let mut turned = 0;
            for (a, b) in before.chunks(per).zip(now.chunks(per)) {
                assert!(middle(a).distance(middle(b)) < 1e-3, "{n}: in place");
                let c = middle(a);
                let want = Transform::Rotate {
                    center: c,
                    angle: 0.4,
                };
                turned += usize::from(b[0].0.distance(want.point(a[0].0)) < 1e-2);
            }
            assert_eq!(turned, now.len() / per, "{n}: every copy turned");
            sk.undo().unwrap();
            assert!(lines(&sk, &ids)[0].0.distance(before[0].0) < 1e-9);
        }
    }

    /// Scale has the same choice: the whole pattern with its spacing, or
    /// each shape in place.
    #[test]
    fn scaling_a_pattern_keeps_it_together() {
        for (n, (mut sk, ids, per)) in kinds().into_iter().enumerate() {
            let before = lines(&sk, &ids);
            let t = Transform::Scale {
                center: v(7.0, 3.0),
                factor: 2.0,
            };
            let plan = transform(sk.document(), &ids, t, false).unwrap();
            sk.apply(&plan.command).unwrap();
            for (now, was) in lines(&sk, &ids).iter().zip(&before) {
                assert!(now.0.distance(t.point(was.0)) < 1e-4, "{n}");
            }
            sk.undo().unwrap();
            let plan =
                transform_patterns(sk.document(), &ids, t, false, PatternMode::Each).unwrap();
            sk.apply(&plan.command).unwrap();
            let middle = |ls: &[(Vec2, Vec2)]| {
                ls.iter().fold(Vec2::ZERO, |a, l| a + l.0) * (1.0 / ls.len() as f64)
            };
            for (a, b) in before.chunks(per).zip(lines(&sk, &ids).chunks(per)) {
                assert!(middle(a).distance(middle(b)) < 1e-2, "{n}: in place");
            }
        }
    }

    /// Moving a circular pattern by a copy moves its centre too, so it stays
    /// one arrangement.
    #[test]
    fn a_circular_pattern_moves_with_its_centre() {
        let (mut sk, ids, _) = patterned(|sk| circular(sk, true));
        let before = lines(&sk, &ids);
        let d = v(13.0, -4.0);
        let plan = transform(
            sk.document(),
            &ids[ids.len() - 1..],
            Transform::Move(d),
            false,
        );
        sk.apply(&plan.unwrap().command).unwrap();
        for (now, was) in lines(&sk, &ids).iter().zip(&before) {
            assert!(now.0.distance(was.0 + d) < 1e-4);
        }
    }

    #[test]
    fn negated_expressions_stay_readable() {
        assert_eq!(negated("10.25"), "-10.25");
        assert_eq!(negated("-10.276"), "10.276");
        assert_eq!(negated("pitch / 2"), "-(pitch / 2)");
        assert_eq!(negated("-(pitch / 2)"), "pitch / 2");
    }

    /// Regression (#537): moving a whole pattern, its source, or any copy
    /// moves the source and the copies follow, in one undo step; however
    /// far, the construction circle that isn't selected comes along.
    #[test]
    fn moving_a_pattern_moves_its_source() {
        for far in [v(3.0, -2.0), v(250.0, 400.0)] {
            for which in 0..4 {
                let (mut sk, l, copies) = octagon_pattern();
                let sel: Vec<_> = match which {
                    0 => l.iter().chain(&copies).copied().collect(),
                    1 => l.clone(),
                    2 => vec![copies[11]],
                    _ => sk.document().entities().iter().map(|(id, _)| id).collect(),
                };
                let before: Vec<_> = l
                    .iter()
                    .chain(&copies)
                    .map(|id| sk.document().line(*id).unwrap())
                    .collect();
                let plan = transform(sk.document(), &sel, Transform::Move(far), false)
                    .unwrap_or_else(|e| panic!("{which} {far:?}: {e:?}"));
                sk.apply(&plan.command).unwrap();
                assert!(sk.state().converged);
                for (id, was) in l.iter().chain(&copies).zip(&before) {
                    let now = sk.document().line(*id).unwrap();
                    assert!(now.a.distance(was.a + far) < 1e-4, "{which} {far:?} {id:?}");
                    assert!(now.b.distance(was.b + far) < 1e-4, "{which} {far:?} {id:?}");
                }
                sk.undo().unwrap();
                assert!(
                    sk.document().line(l[0]).unwrap().a.distance(before[0].a) < 1e-9,
                    "one undo step"
                );
            }
        }
    }

    /// #537: a blocked move always gives a real reason.
    #[test]
    fn a_blocked_move_says_what_blocks_it() {
        // A fixed source point, moved by a copy: the fix is named.
        let (sk, l, copies) = octagon_pattern();
        let mut d = sk.document().clone();
        let Some(Geom::Line { start, .. }) = d.entity(l[0]).map(|e| e.geom.clone()) else {
            panic!("a line");
        };
        let fix = con(&mut d, Constraint::Fix { point: start });
        assert_eq!(
            transform(&d, &copies, Transform::Move(v(1.0, 0.0)), false),
            Err(ModifyError::Blocked(vec![fix]))
        );
        // Its centre fixed instead, which isn't selected: what ties the
        // octagon to it is named.
        let (sk, l, _) = octagon_pattern();
        let mut d = sk.document().clone();
        let centre = d
            .entities()
            .iter()
            .find_map(|(_, e)| match e.geom {
                Geom::Circle { center, .. } => Some(center),
                _ => None,
            })
            .unwrap();
        con(&mut d, Constraint::Fix { point: centre });
        match transform(&d, &l, Transform::Move(v(90.0, 0.0)), false) {
            Err(ModifyError::Blocked(cs)) => {
                assert!(!cs.is_empty());
                assert!(cs.iter().all(|c| d.constraint(*c).is_some()));
            }
            other => panic!("{other:?}"),
        }
        // A locked layer says so.
        let (mut sk, l, _) = octagon_pattern();
        sk.apply(&Command::SetLayerLocked {
            id: Document::default_layer(),
            locked: true,
        })
        .unwrap();
        match transform(sk.document(), &l, Transform::Move(v(1.0, 0.0)), false) {
            Err(ModifyError::Refused(why)) => assert!(why.contains("locked"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    /// #537: a mirrored copy alone can't be moved, and says why; with its
    /// source it follows.
    #[test]
    fn a_mirrored_copy_moves_with_its_source_only() {
        let mut d = Document::new();
        let (m0, m1) = (pt(&mut d, 0.0, -50.0), pt(&mut d, 0.0, 50.0));
        let axis = line(&mut d, m0, m1);
        let (a, b) = (pt(&mut d, 5.0, 0.0), pt(&mut d, 15.0, 0.0));
        let l = line(&mut d, a, b);
        let mut sk = Sketcher::new(d);
        sk.apply(&Command::AddRecipe {
            kind: RecipeKind::Mirror { axis },
            sources: vec![l],
        })
        .unwrap();
        let copy = sk
            .document()
            .driven_entities()
            .into_keys()
            .find(|id| sk.document().line(*id).is_some())
            .unwrap();
        let t = Transform::Move(v(0.0, 7.0));
        assert!(matches!(
            transform(sk.document(), &[copy], t, false),
            Err(ModifyError::Refused(_))
        ));
        let plan = transform(sk.document(), &[l, copy], t, false).unwrap();
        sk.apply(&plan.command).unwrap();
        let (now, mirrored) = (
            sk.document().line(l).unwrap(),
            sk.document().line(copy).unwrap(),
        );
        assert!(now.a.distance(v(5.0, 7.0)) < 1e-6);
        assert!((mirrored.a.y - 7.0).abs() < 1e-6 && (mirrored.a.x + 5.0).abs() < 1e-6);
    }

    /// #436: a gradient with Rotate with shape turns with its region's
    /// curves; with it off the frame stays page-aligned.
    #[test]
    fn a_gradient_turns_with_its_shape_unless_told_not_to() {
        for follow in [true, false] {
            let mut d = Document::new();
            let _ = rectangle(&mut d);
            let mut sk = Sketcher::new(d);
            let key = sk.regions().first().unwrap().key.clone();
            let mut g = crate::gradient::Gradient::linear_from([0, 0, 0]);
            g.rotate_with_shape = follow;
            sk.apply(&Command::SetRegionFill {
                regions: vec![key.clone()],
                fill: Some(crate::region_fill::RegionFill {
                    fill: crate::style::Fill::Colour([0, 0, 0]),
                    opacity: 1.0,
                    gradient: Some(Box::new(g)),
                    halftone: None,
                }),
            })
            .unwrap();
            let doc = sk.document().clone();
            let curves: Vec<EntityId> = key.bounds.iter().map(|b| EntityId::new(*b)).collect();
            let plan = transform(
                &doc,
                &curves,
                Transform::Rotate {
                    center: v(0.0, 0.0),
                    angle: 0.3,
                },
                false,
            )
            .unwrap();
            let turned = plan.command.clone();
            let has_fill = match &turned {
                Command::Compound { commands, .. } => commands.iter().any(|c| {
                    matches!(c, Command::SetRegionFill { fill: Some(f), .. }
                        if f.gradient.as_ref().is_some_and(|g| (g.frame_angle - 0.3).abs() < 1e-12))
                }),
                _ => false,
            };
            assert_eq!(has_fill, follow, "follow = {follow}");
        }
    }
    #[test]
    fn a_halftone_turns_with_its_shape_and_is_one_undo_step() {
        let mut d = Document::new();
        let _ = rectangle(&mut d);
        let mut sk = Sketcher::new(d);
        let key = sk.regions().first().unwrap().key.clone();
        let fill = crate::region_fill::RegionFill {
            halftone: Some(Box::default()),
            ..crate::region_fill::RegionFill::colour([0, 0, 0])
        };
        sk.apply(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(fill.clone()),
        })
        .unwrap();
        assert_eq!(sk.document().region_fill(&key), Some(&fill));
        let curves: Vec<EntityId> = key.bounds.iter().map(|b| EntityId::new(*b)).collect();
        let plan = transform(
            sk.document(),
            &curves,
            Transform::Rotate {
                center: v(0.0, 0.0),
                angle: 0.3,
            },
            false,
        )
        .unwrap();
        sk.apply(&plan.command).unwrap();
        let turned = sk.region_fills().iter().flatten().next().unwrap();
        let h = turned.halftone.as_deref().unwrap();
        assert!((h.frame_angle - 0.3).abs() < 1e-12, "{}", h.frame_angle);
        sk.undo().unwrap();
        assert_eq!(sk.document().region_fill(&key), Some(&fill));
        sk.undo().unwrap();
        assert_eq!(sk.document().region_fill(&key), None);
    }
}
