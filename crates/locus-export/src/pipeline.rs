// SPDX-License-Identifier: AGPL-3.0-or-later

//! First export stage: collect exportable geometry and chain it into paths
//! (SPEC §8 pipeline, #125).
//!
//! The result, [`ExportModel`], is a plain value owned by the exporter. Every
//! later stage (validation, auto-fix, ordering, writers) reads or edits this
//! model and never the [`Document`] (SPEC §11).

use crate::pieces::Pieces;
use locus_doc::{
    Align, Document, EntityId, Geom, LayerId, LineStyle, Operation, PlotFill, Stroke, StrokeStyles,
    Style,
};
use locus_geom::{Aabb, Arc, Circle, Cubic, EXPORT_TOL, Line, Piece, Vec2};
use std::cell::OnceCell;
use std::collections::HashMap;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The stroke width machine layers export with when the profile sets none,
/// mm: the hairline LightBurn and the vinyl-cutter apps read as a cut line
/// (SPEC §7, #284).
pub const DEFAULT_HAIRLINE_MM: f64 = 0.1;

/// How one path's stroke is written (SPEC §7, §8; #284): resolved from the
/// object's style on a Draw layer, or the layer colour and hairline on a
/// machine layer. Paths have no fill: fills belong to regions (#451,
/// [`ExportFill`]) and are written under every stroke.
#[derive(Debug, Clone, PartialEq)]
pub struct Paint {
    pub stroke: [u8; 3],
    /// Stroke width, mm.
    pub width: f64,
    /// `0..=1`.
    pub opacity: f64,
    /// The plotter pen, on Draw layers.
    pub pen: Option<u32>,
    /// Caps, joins and alignment (#428): the object's on a Draw layer,
    /// the default elsewhere (machine software reads the hairline only).
    pub line: LineStyle,
    /// A line of a gradient's hatch (#436), not a stroke of its own: the
    /// preview draws it fine. Written like any other path.
    pub hatch: bool,
}

/// One drawable primitive, in document millimetres (Y-up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Line(Line),
    /// Counter-clockwise from `start` to `end` (SPEC §4).
    Arc(Arc),
    Circle(Circle),
    /// Cubic Bézier (SPEC §4). SVG and PDF write it as a curve; DXF R12 and the
    /// geometric checks use [`Shape::pieces`].
    Cubic(Cubic),
}

impl From<locus_doc::boolean::Stretch> for Shape {
    fn from(s: locus_doc::boolean::Stretch) -> Self {
        use locus_doc::boolean::Stretch;
        match s {
            Stretch::Line(l) => Shape::Line(l),
            Stretch::Arc(a) => Shape::Arc(a),
            Stretch::Cubic(c) => Shape::Cubic(c),
        }
    }
}

impl Shape {
    /// The ends other curves can join; `None` for a circle or a curve
    /// closed on itself.
    #[must_use]
    pub fn open_ends(&self) -> Option<(Vec2, Vec2)> {
        self.ends()
            .filter(|(a, b)| a.distance(*b) > locus_region::SNAP)
    }

    #[must_use]
    pub fn bbox(&self) -> Aabb {
        match self {
            Shape::Line(l) => l.bbox(),
            Shape::Arc(a) => a.bbox(),
            Shape::Circle(c) => c.bbox(),
            Shape::Cubic(c) => c.bbox(),
        }
    }

    #[must_use]
    pub fn length(&self) -> f64 {
        match self {
            Shape::Line(l) => l.length(),
            Shape::Arc(a) => a.length(),
            Shape::Circle(c) => c.length(),
            Shape::Cubic(c) => c.length(),
        }
    }

    /// Too small to cut: shorter than the export tolerance (SPEC §8).
    #[must_use]
    pub fn is_degenerate(&self) -> bool {
        match self {
            Shape::Line(l) => l.length() <= EXPORT_TOL,
            Shape::Arc(a) => a.is_degenerate() || a.length() <= EXPORT_TOL,
            Shape::Circle(c) => c.radius <= EXPORT_TOL,
            Shape::Cubic(c) => c.length() <= EXPORT_TOL,
        }
    }

    /// Natural endpoints (circles have none).
    pub(crate) fn ends(&self) -> Option<(Vec2, Vec2)> {
        match self {
            Shape::Line(l) => Some((l.a, l.b)),
            Shape::Arc(a) => Some((a.start, a.end)),
            Shape::Circle(_) => None,
            Shape::Cubic(c) => Some((c.p0, c.p1)),
        }
    }

    /// A Bézier as lines and arcs within [`EXPORT_TOL`]; any other shape is
    /// its own single piece (a circle has none, see [`Shape::Circle`]).
    #[must_use]
    pub fn pieces(&self) -> Vec<Shape> {
        match self {
            Shape::Cubic(c) => c
                .to_pieces(EXPORT_TOL)
                .into_iter()
                .map(|p| match p {
                    Piece::Line(l) => Shape::Line(l),
                    Piece::Arc(a) => Shape::Arc(a),
                })
                .collect(),
            other => vec![*other],
        }
    }

    /// [`Self::pieces`] in travel order, each with whether it runs backwards
    /// (`true` for a Bézier's clockwise arcs: every arc is stored CCW), so
    /// the pieces join end to end.
    #[must_use]
    pub fn pieces_oriented(&self) -> Vec<(Shape, bool)> {
        match self {
            Shape::Cubic(c) => c
                .to_pieces_oriented(EXPORT_TOL)
                .into_iter()
                .map(|(p, back)| match p {
                    Piece::Line(l) => (Shape::Line(l), back),
                    Piece::Arc(a) => (Shape::Arc(a), back),
                })
                .collect(),
            other => vec![(*other, false)],
        }
    }

    /// Intersection points with another shape (collinear overlaps excluded).
    /// A Bézier is compared through its arc approximation.
    #[must_use]
    pub fn intersections(&self, o: &Shape) -> Vec<Vec2> {
        if matches!(self, Shape::Cubic(_)) || matches!(o, Shape::Cubic(_)) {
            let (a, b) = (self.pieces(), o.pieces());
            return a
                .iter()
                .flat_map(|x| b.iter().flat_map(move |y| x.intersections(y)))
                .collect();
        }
        match (self, o) {
            (Shape::Line(a), Shape::Line(b)) => a.intersect_line(b).into_iter().collect(),
            (Shape::Line(a), Shape::Arc(b)) | (Shape::Arc(b), Shape::Line(a)) => a.intersect_arc(b),
            (Shape::Line(a), Shape::Circle(b)) | (Shape::Circle(b), Shape::Line(a)) => {
                a.intersect_circle(b)
            }
            (Shape::Arc(a), Shape::Arc(b)) => a.intersect_arc(b),
            (Shape::Arc(a), Shape::Circle(b)) | (Shape::Circle(b), Shape::Arc(a)) => {
                a.intersect_circle(b)
            }
            (Shape::Circle(a), Shape::Circle(b)) => a.intersect_circle(b),
            (Shape::Cubic(_), _) | (_, Shape::Cubic(_)) => Vec::new(),
        }
    }
}

/// A shape placed in a path, possibly traversed backwards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathSeg {
    pub entity: EntityId,
    pub shape: Shape,
    /// Traversed end → start (arcs keep their CCW definition; writers use [`PathSeg::start`] / [`PathSeg::end`]).
    pub reversed: bool,
}

impl PathSeg {
    /// Where the pen enters this segment. For a circle, the angle-0 point.
    #[must_use]
    pub fn start(&self) -> Vec2 {
        match (self.shape.ends(), self.reversed) {
            (Some((_, b)), true) => b,
            (Some((a, _)), false) => a,
            (None, _) => self.circle_point(),
        }
    }

    /// Where the pen leaves this segment.
    #[must_use]
    pub fn end(&self) -> Vec2 {
        match (self.shape.ends(), self.reversed) {
            (Some((a, _)), true) => a,
            (Some((_, b)), false) => b,
            (None, _) => self.circle_point(),
        }
    }

    fn circle_point(&self) -> Vec2 {
        match self.shape {
            Shape::Circle(c) => c.center + Vec2::new(c.radius, 0.0),
            _ => Vec2::ZERO,
        }
    }

    fn flipped(mut self) -> Self {
        self.reversed = !self.reversed;
        self
    }
}

/// Segments joined end to end. A circle is a one-segment closed path.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportPath {
    pub segs: Vec<PathSeg>,
    pub closed: bool,
    /// How this path is written when it isn't its object's own stroke: an
    /// extra stroke (#429) or a dash already split off (#427). `None` uses
    /// the object's style.
    pub paint: Option<Paint>,
}

impl ExportPath {
    #[must_use]
    pub fn start(&self) -> Vec2 {
        self.segs.first().map_or(Vec2::ZERO, PathSeg::start)
    }

    #[must_use]
    pub fn end(&self) -> Vec2 {
        self.segs.last().map_or(Vec2::ZERO, PathSeg::end)
    }

    #[must_use]
    pub fn entities(&self) -> Vec<EntityId> {
        self.segs.iter().map(|s| s.entity).collect()
    }

    #[must_use]
    pub fn bbox(&self) -> Option<Aabb> {
        self.segs.iter().map(|s| s.shape.bbox()).reduce(Aabb::union)
    }
}

/// A joined shape with no result (#868).
#[derive(Debug, Clone, PartialEq)]
pub struct BrokenBoolean {
    pub op: locus_region::BoolOp,
    /// Whether its original shapes were going out anyway.
    pub keep_sources: bool,
    /// The curves it was made from that are still there.
    pub entities: Vec<EntityId>,
}

/// One exported layer.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportLayer {
    pub id: LayerId,
    pub name: String,
    pub colour: [u8; 3],
    pub operation: Operation,
    pub paths: Vec<ExportPath>,
    /// Zero-length entities set aside during collection; never written.
    pub degenerate: Vec<EntityId>,
    /// The source curves of each Intersect whose result has no area (#708):
    /// nothing is replaced, so they go out as they are.
    pub empty_intersects: Vec<Vec<EntityId>>,
    /// The curves of each joined shape on this layer that stored no picks.
    pub old_booleans: Vec<Vec<EntityId>>,
    /// The joined shapes on this layer that are broken (#868).
    pub broken_booleans: Vec<BrokenBoolean>,
    /// Sides shared with a boolean's shapes that its outline draws (#866):
    /// they close a shape that ends on them.
    pub closing: Vec<Shape>,
    /// Stroke width of a machine layer, mm: the profile's hairline, or
    /// [`DEFAULT_HAIRLINE_MM`] (SPEC §7, #284).
    pub hairline: f64,
    /// Each exported entity's own style (SPEC §4, #287); used on Draw layers.
    pub styles: BTreeMap<EntityId, Style>,
    /// Machine layers: cut the centreline or the styled outline (#428).
    pub stroke_styles: StrokeStyles,
    /// Draw layers: how a plotter draws strokes wider than its pen (#578).
    pub plot_fill: PlotFill,
    /// The outline of an engrave fill whose mode doesn't mark it (Fill,
    /// #455): never written, kept so a preview can show where the fill is
    /// (#531: a narrow fill's hatch thins to nothing when zoomed out).
    pub edges: Vec<ExportPath>,
    /// Engrave layers: regions whose gradient is hatched (#436), until the
    /// operation uses them.
    pub gradient_areas: Vec<crate::gradient_hatch::GradientArea>,
    /// Engrave layers: the areas other layers knock out of its fill (#459),
    /// each an outline and its holes, until the operation uses them.
    pub knockouts: Vec<Vec<locus_region::Loop>>,
    /// Outlines a joined shape holds or crosses (#870), and what it covers
    /// of them: engraving leaves that to the result.
    pub under_results: Vec<(BTreeSet<EntityId>, locus_region::Area)>,
    /// Those joined shapes' own loops, engraved in place of their outlines:
    /// an outline that runs along a shape's is exported once for both.
    pub result_loops: Vec<locus_region::Loop>,
    /// The layer's blend mode and opacity (#459), on Draw layers; machine
    /// layers stay Normal and opaque (their software reads paths).
    pub blend: locus_doc::BlendMode,
    pub opacity: f64,
    /// **Cover layers below** (#875): this layer's fills go over everything
    /// on the layers before it. See [`ExportModel::bands`].
    pub covers_below: bool,
    /// A machine's layer, whatever `operation` says here: its lines are
    /// never covered (#875).
    pub machine: bool,
    /// Objects whose outline is hidden (#698): left out of `paths`, so no
    /// writer draws them and no machine cuts them; their regions' fills
    /// still go out. Kept for the validator, with what is left of each.
    pub unstroked: Vec<Unstroked>,
    /// Engrave layers: the closed outlines with a hidden part (#698). Their
    /// inside is engraved as any other's, until the operation uses them.
    pub hidden_loops: Vec<ExportPath>,
    /// Cut and Drag knife layers: the dots of halftones cut out as holes
    /// (#1043). Kept apart so cutting order and the checks, which compare
    /// every path with every other, never see them (they can't touch each
    /// other or an outline); [`ExportModel::place_holes`] puts them in
    /// `paths`.
    pub holes: Vec<Vec<ExportPath>>,
    /// What became of each region's dots.
    pub hole_notes: Vec<HoleNote>,
    /// Draw and Engrave layers: each region's halftone dots, until
    /// [`crate::marks::mark_dots`] turns them into what the machine does
    /// with them. Its marks join `holes`, which keeps them away from the
    /// checks, the joining and the cutting order.
    pub dot_fills: Vec<DotFill>,
    /// What became of those dots.
    pub dot_notes: Vec<DotNote>,
    /// Draw layers: each curve of a group of strokes painted as one, with
    /// the group's id (#619, [`Document::merged_strokes`]).
    pub merged: BTreeMap<EntityId, EntityId>,
}

/// What a writer with opacity paints in one go ([`ExportLayer::painted`]).
#[derive(Debug, Clone, PartialEq)]
// Nearly all are `One`, so boxing it would cost more than the space it saves.
#[allow(clippy::large_enum_variant)]
pub enum Painted<'a> {
    /// A path, in its paint.
    One(&'a ExportPath, Paint),
    /// Strokes of one path whose style changes along it (#619): drawn
    /// opaque, as their paints say, then faded together, so their overlaps
    /// are no darker than the rest.
    Merged {
        opacity: f64,
        paths: Vec<(&'a ExportPath, Paint)>,
    },
}

impl ExportLayer {
    /// A layer with nothing in it yet, default hairline and no styles.
    #[must_use]
    pub fn new(id: LayerId, name: String, colour: [u8; 3], operation: Operation) -> Self {
        Self {
            id,
            name,
            colour,
            operation,
            paths: Vec::new(),
            degenerate: Vec::new(),
            hairline: DEFAULT_HAIRLINE_MM,
            styles: BTreeMap::new(),
            stroke_styles: StrokeStyles::default(),
            plot_fill: PlotFill::default(),
            edges: Vec::new(),
            gradient_areas: Vec::new(),
            knockouts: Vec::new(),
            under_results: Vec::new(),
            result_loops: Vec::new(),
            blend: locus_doc::BlendMode::Normal,
            opacity: 1.0,
            covers_below: false,
            machine: false,
            unstroked: Vec::new(),
            hidden_loops: Vec::new(),
            holes: Vec::new(),
            hole_notes: Vec::new(),
            dot_fills: Vec::new(),
            dot_notes: Vec::new(),
            merged: BTreeMap::new(),
            empty_intersects: Vec::new(),
            old_booleans: Vec::new(),
            broken_booleans: Vec::new(),
            closing: Vec::new(),
        }
    }

    /// What `path` covers as drawn: its bounds grown by its stroke's reach.
    #[must_use]
    pub fn drawn_box(&self, path: &ExportPath) -> Option<Aabb> {
        let b = path.bbox()?;
        let paint = self.paint(path);
        let w = paint.width.max(0.0);
        if self.uses_object_style() && !paint.line.is_default() {
            return locus_stroke::bounds(&path_chain(path), w, &paint.line);
        }
        let r = Vec2::new(1.0, 1.0) * (w / 2.0);
        Some(Aabb::from_points(b.min - r, b.max + r))
    }

    /// The layer's paths in paint order, the strokes that merge (#619)
    /// together where the first of them is. SVG, PDF, PNG and the canvas's
    /// blend scene all paint this, so they can't disagree.
    #[must_use]
    pub fn painted(&self) -> Vec<Painted<'_>> {
        let mut out: Vec<Painted<'_>> = Vec::with_capacity(self.paths.len());
        let mut at: BTreeMap<EntityId, usize> = BTreeMap::new();
        for p in &self.paths {
            let paint = self.paint(p);
            // A hatched gradient's lines are its fill's, not the stroke's.
            let group = p
                .segs
                .first()
                .and_then(|s| self.merged.get(&s.entity))
                .filter(|_| !paint.hatch);
            let Some(group) = group else {
                out.push(Painted::One(p, paint));
                continue;
            };
            let i = *at.entry(*group).or_insert_with(|| {
                out.push(Painted::Merged {
                    opacity: paint.opacity,
                    paths: Vec::new(),
                });
                out.len() - 1
            });
            if let Painted::Merged { paths, .. } = &mut out[i] {
                let opacity = 1.0;
                paths.push((p, Paint { opacity, ..paint }));
            }
        }
        // All that is left of a group here (an export of the selection) is
        // a path like any other.
        for p in &mut out {
            if let Painted::Merged { opacity, paths } = p
                && let [(path, paint)] = paths.as_slice()
            {
                let opacity = *opacity;
                *p = Painted::One(
                    path,
                    Paint {
                        opacity,
                        ..paint.clone()
                    },
                );
            }
        }
        out
    }

    /// Is the layer drawn as a group of its own, blended or see-through?
    #[must_use]
    pub fn blended(&self) -> bool {
        !self.blend.is_normal() || self.opacity < 1.0
    }

    /// Does this layer write each object's own style? Only Draw does; the
    /// machine layers write the profile's colour and hairline, because
    /// LightBurn and the vinyl-cutter apps read colour as the operation
    /// (SPEC §7, owner decision 2026-11-13, #284).
    #[must_use]
    pub fn uses_object_style(&self) -> bool {
        matches!(self.operation, Operation::Draw)
    }

    fn style_of(&self, entity: EntityId) -> Style {
        self.styles.get(&entity).cloned().unwrap_or_default()
    }

    /// How `path` is written. A path is chained from segments of one style
    /// ([`ExportLayer::chain`]), so its first segment speaks for it.
    #[must_use]
    pub fn paint(&self, path: &ExportPath) -> Paint {
        if let Some(p) = &path.paint {
            return p.clone();
        }
        if !self.uses_object_style() {
            return Paint {
                hatch: false,
                stroke: self.colour,
                width: self.hairline,
                opacity: 1.0,
                pen: None,
                line: LineStyle::default(),
            };
        }
        let s = path
            .segs
            .first()
            .map_or_else(Style::default, |seg| self.style_of(seg.entity));
        Paint {
            hatch: false,
            stroke: match s.stroke {
                Stroke::ByLayer => self.colour,
                Stroke::Colour(c) => c,
            },
            width: s.width,
            opacity: s.opacity,
            pen: Some(s.pen),
            line: s.line,
        }
    }

    /// The dashes of `path` as paths of their own (pen-down strokes, #427),
    /// when it has a dash pattern; `None` otherwise or past the dash limit
    /// (the path is then written solid; export reports nothing extra).
    #[must_use]
    pub fn dash_paths(&self, path: &ExportPath) -> Option<Vec<ExportPath>> {
        let entity = path.segs.first()?.entity;
        let paint = self.paint(path);
        let d = paint.line.dash?;
        let runs =
            locus_stroke::dashes(&path_chain(path), &d, &locus_stroke::Limits::default()).ok()?;
        // Each dash is drawn solid, in the stroke's paint.
        let solid = Paint {
            line: LineStyle {
                dash: None,
                ..paint.line.clone()
            },
            ..paint
        };
        Some(
            runs.iter()
                .filter(|c| !c.segs.is_empty())
                .map(|c| ExportPath {
                    segs: c.segs.iter().map(|s| seg_path(*s, entity)).collect(),
                    closed: false,
                    paint: Some(solid.clone()),
                })
                .collect(),
        )
    }

    /// `path` once per colour its artwork brush paints (#431), each copy's
    /// own with colour jitter (#622), each with the artwork of that colour;
    /// as it is when there is only the stroke's.
    fn art_colour_paths(&self, path: ExportPath) -> Vec<ExportPath> {
        let paint = self.paint(&path);
        // Jittered copies start from the stroke colour (#622).
        let line = paint.line.with_stroke_colour(paint.stroke);
        let colours =
            line.art_colours_along(&[path_chain(&path)], &locus_stroke::Limits::default());
        if colours.iter().all(Option::is_none) {
            return vec![path];
        }
        colours
            .into_iter()
            .map(|c| ExportPath {
                paint: Some(Paint {
                    stroke: c.unwrap_or(paint.stroke),
                    line: LineStyle {
                        extra: Vec::new(),
                        ..line.artwork_only(c)
                    },
                    ..paint.clone()
                }),
                ..path.clone()
            })
            .collect()
    }

    /// The extra strokes of `path` (#429) as paths of their own, each at its
    /// offset with its own width, colour, pen, dash and cap; the object's
    /// own stroke is `path` itself. Empty without extras, or when they can't
    /// be built.
    #[must_use]
    pub fn extra_stroke_paths(&self, path: &ExportPath) -> Vec<ExportPath> {
        let Some(entity) = path.segs.first().map(|s| s.entity) else {
            return Vec::new();
        };
        let base = self.paint(path);
        if base.line.extra.is_empty() {
            return Vec::new();
        }
        let Ok(strokes) = locus_stroke::layer_strokes(
            &path_chain(path),
            base.width,
            &base.line,
            &locus_stroke::Limits::default(),
        ) else {
            return Vec::new();
        };
        strokes
            .into_iter()
            .skip(1)
            .flat_map(|ls| {
                let paint = Paint {
                    hatch: false,
                    stroke: ls.colour.unwrap_or(base.stroke),
                    width: ls.width,
                    opacity: base.opacity,
                    pen: base.pen.map(|p| ls.pen.unwrap_or(p)),
                    line: ls.line,
                };
                ls.chains.into_iter().map(move |c| ExportPath {
                    segs: c.segs.iter().map(|s| seg_path(*s, entity)).collect(),
                    closed: c.closed,
                    paint: Some(paint.clone()),
                })
            })
            .collect()
    }

    /// The stroke of `path` as filled outline loops, when a writer can't
    /// draw it as a stroke: on a Draw layer, a closed path aligned inside or
    /// outside (SVG, PDF and PNG centre every stroke), or any path with a
    /// width profile (no format has variable-width strokes, #426), written
    /// with its fitted cubics. `None` otherwise, or when the outline can't
    /// be built (the stroke is then written centred, at its plain width).
    #[must_use]
    pub fn outline(&self, path: &ExportPath) -> Option<Vec<ExportPath>> {
        if !self.uses_object_style() {
            return None;
        }
        let mut p = self.paint(path);
        // The extra strokes are paths of their own
        // ([`Self::with_extra_strokes`]): this is the object's own stroke.
        p.line.extra.clear();
        if p.line.shaped() {
            return outline_curves(path, p.width, &p.line);
        }
        if !path.closed || p.line.align == Align::Centre {
            return None;
        }
        outline_paths(path, p.width, &p.line)
    }

    /// Chain segments into paths, never joining two objects whose styles
    /// differ on a layer that writes object styles (they would be written
    /// as one path, in one style), nor, on a Styled machine layer, two
    /// objects whose line styles differ (each follows its own strokes).
    ///
    /// Styled strokes run by the one rule of [`locus_stroke::walk`] (#579),
    /// as the canvas draws them. A plain stroke (round, centred, one width)
    /// looks the same however it is walked, and a machine's centreline has
    /// no ends to draw: those use [`chain`], which runs on through junctions
    /// for fewer pen lifts.
    #[must_use]
    pub fn chain(&self, segs: Vec<PathSeg>) -> Vec<ExportPath> {
        struct Curve {
            seg: PathSeg,
            profile: Option<locus_stroke::WidthProfile>,
            plain: bool,
        }
        let drawn = self.uses_object_style();
        if !drawn && self.stroke_styles != StrokeStyles::Styled {
            return chain(segs);
        }
        // Group in first-seen order, so the output stays deterministic.
        let mut groups: Vec<(Style, Vec<Curve>)> = Vec::new();
        for seg in segs {
            let st = self.style_of(seg.entity);
            let plain = if drawn {
                st.line.is_default()
            } else {
                // On a machine layer only line styles change what it cuts.
                !st.line.machine_styled()
            };
            let (base, profile) = locus_doc::strokes::split_profile(&st);
            let c = Curve {
                seg,
                profile,
                plain,
            };
            match groups.iter_mut().find(|(g, _)| *g == base) {
                Some((_, v)) => v.push(c),
                None => groups.push((base, vec![c])),
            }
        }
        let mut out = Vec::new();
        // A machine layer cuts plain curves together, whatever their style.
        let mut together = Vec::new();
        for (_, curves) in groups {
            let ends: Vec<_> = curves.iter().map(|c| c.seg.shape.open_ends()).collect();
            let joins = |i: usize, j: usize| {
                let (a, b) = (&curves[i], &curves[j]);
                !a.plain
                    && !b.plain
                    && locus_doc::strokes::profiles_join(a.profile.as_ref(), b.profile.as_ref())
            };
            let mut plain = Vec::new();
            for w in locus_stroke::walk(&ends, joins) {
                if let [(i, _)] = w.items[..]
                    && curves[i].plain
                {
                    plain.push(i);
                    continue;
                }
                out.push(ExportPath {
                    segs: w
                        .items
                        .iter()
                        .map(|&(i, back)| PathSeg {
                            reversed: back,
                            ..curves[i].seg
                        })
                        .collect(),
                    closed: w.closed,
                    paint: None,
                });
            }
            plain.sort_unstable();
            let plain = plain.into_iter().map(|i| curves[i].seg);
            if drawn {
                out.extend(chain(plain.collect()));
            } else {
                together.extend(plain);
            }
        }
        // Back in document order, so a join doesn't depend on the styles.
        together.sort_by_key(|s| s.entity);
        out.extend(chain(together));
        out
    }

    /// Rebuild `paths` from the current segments (after an edit).
    pub fn rechain(&mut self) {
        let segs: Vec<PathSeg> = self
            .paths
            .drain(..)
            .flat_map(|p| p.segs)
            .map(|mut s| {
                s.reversed = false;
                s
            })
            .collect();
        self.paths = self.chain(segs);
    }
}

/// What still goes out of a shape whose outline is hidden (#698).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Nothing: no machine or file sees the shape.
    Nothing,
    /// A fill only: formats and machines that take lines alone leave it out.
    Fill,
    /// Lines: its fill's hatch, or the drawn rest of its path.
    Lines,
}

/// One shape's hidden outlines (#698).
#[derive(Debug, Clone, PartialEq)]
pub struct Unstroked {
    /// The hidden curves (the drawn ones of the same shape aren't listed).
    pub entities: Vec<EntityId>,
    pub reach: Reach,
}

impl Unstroked {
    fn new(entities: Vec<EntityId>) -> Self {
        Self {
            entities,
            reach: Reach::Nothing,
        }
    }
}

/// The note for gradients "Hatch lines" can't hatch (#649), in plain words;
/// the export dialog and the CLI say the same.
#[must_use]
pub fn no_hatch_settings_note(n: usize) -> String {
    if n == 1 {
        "1 gradient has no hatch settings and stays a gradient".to_owned()
    } else {
        format!("{n} gradients have no hatch settings and stay as gradients")
    }
}

/// What SVG, PDF and PNG write a gradient as (#649), chosen at export time
/// for the whole file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum GradientsAs {
    /// What each gradient says (its own "Lines" setting).
    #[default]
    Gradient,
    /// The hatch lines of each gradient's own settings, in place of it.
    Lines,
    /// The gradient with its hatch lines over it.
    Both,
}

/// One filled region (SPEC §6.3, #451): its outer loop and holes as closed
/// paths, filled even-odd so the holes stay open, written under every stroke.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportFill {
    /// The layer of the region's outline: the file and group it goes in.
    pub layer: LayerId,
    /// Outer loop first, then the holes; each closed.
    pub paths: Vec<ExportPath>,
    pub colour: [u8; 3],
    /// `0..=1`.
    pub opacity: f64,
    /// A gradient instead of `colour` (#436), with its frame on the page.
    pub gradient: Option<(locus_doc::gradient::Gradient, locus_doc::gradient::Frame)>,
    /// The gradient as lines, when it asks for that on machines (#436): what
    /// pen plotters, DXF and plugin writers draw in its place.
    pub hatch: Vec<ExportPath>,
    /// A halftone's dots (#1043), closed paths filled even-odd in `colour`
    /// in place of `paths`, which stays the outline. Empty when none are
    /// made: a writer never fills the outline of a halftone.
    pub halftone: Option<Vec<ExportPath>>,
}

impl ExportFill {
    /// The closed paths a writer fills: the dots of a halftone, else the
    /// outline and holes.
    #[must_use]
    pub fn filled_paths(&self) -> &[ExportPath] {
        self.halftone.as_deref().unwrap_or(&self.paths)
    }
}

/// Everything the exporters need, layers in export order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExportModel {
    pub layers: Vec<ExportLayer>,
    /// Region fills (#451), written before any stroke so no fill hides a line.
    pub fills: Vec<ExportFill>,
    /// Coloured areas no writer gets (#889): see [`ExportModel::lost_fills`].
    pub lost: Vec<LostFill>,
    /// Overrides the bounds the writers place the drawing in. Per-layer export
    /// (#291) sets it to the whole design's bounds, so every layer's file has
    /// the same origin and canvas and the files line up when re-imported.
    pub frame: Option<Aabb>,
    /// Gradients that ask for hatch but are too dense to make (#620): each
    /// region's layer, outline entities and the limit's numbers. Export
    /// reports them; nothing is dropped silently.
    pub too_dense: Vec<(LayerId, Vec<EntityId>, crate::gradient_hatch::TooDense)>,
    /// Booleans' results (#602): the ID their paths' segments carry (the
    /// boolean's, which no entity has) and the source entities they were
    /// made from, so an export of the selection keeps a result when any of
    /// its sources is selected.
    pub results: BTreeMap<EntityId, Vec<EntityId>>,
    /// The Béziers' arc pieces, filled in by the prepare step (#837).
    pub pieces: Pieces,
    /// Halftones left without their dots by a limit (#1043): layer, outline
    /// entities and the numbers, in document order.
    pub too_many_dots: Vec<(LayerId, Vec<EntityId>, crate::halftone::Refused)>,
    /// Halftone areas a machine profile's file doesn't take yet (#1043).
    pub halftones_dropped: Vec<LostFill>,
}

/// One step of the paint order (#875): these fills, then these layers' lines.
#[derive(Debug, Clone, PartialEq)]
pub struct Band<'a> {
    pub fills: Vec<&'a ExportFill>,
    pub layers: Vec<&'a ExportLayer>,
}

impl ExportModel {
    /// What is painted over what, bottom first: SVG, PDF, PNG and the canvas
    /// all follow it, so they can't disagree. With nothing covering this is
    /// one band, every fill and then every line (#451). A covering layer
    /// with a fill starts a new band over what is before it (#875). A
    /// machine's lines go in the top band, so no fill hides them; layers
    /// keep their export order there.
    #[must_use]
    pub fn bands(&self) -> Vec<Band<'_>> {
        let filled: BTreeSet<LayerId> = self.fills.iter().map(|f| f.layer).collect();
        let mut below = false;
        let mut top = 0;
        let band_of: Vec<usize> = self
            .layers
            .iter()
            .map(|l| {
                let fills = filled.contains(&l.id);
                if l.covers_below && fills && below {
                    top += 1;
                }
                below |= fills || !l.paths.is_empty();
                top
            })
            .collect();
        let mut bands: Vec<Band<'_>> = (0..=top)
            .map(|_| Band {
                fills: Vec::new(),
                layers: Vec::new(),
            })
            .collect();
        let of: BTreeMap<LayerId, usize> = self
            .layers
            .iter()
            .zip(&band_of)
            .map(|(l, b)| (l.id, *b))
            .collect();
        for f in &self.fills {
            bands[of.get(&f.layer).copied().unwrap_or(0)].fills.push(f);
        }
        for (l, b) in self.layers.iter().zip(band_of) {
            bands[if l.machine { top } else { b }].layers.push(l);
        }
        bands
    }

    /// Make the pieces of every Bézier in the layers' paths, once.
    pub(crate) fn make_pieces(&mut self) {
        let paths = self
            .layers
            .iter()
            .flat_map(|l| l.paths.iter().chain(&l.edges));
        for s in paths.flat_map(|p| &p.segs) {
            if let Shape::Cubic(c) = &s.shape {
                self.pieces.add(c);
            }
        }
    }

    /// [`path_chain`] of one of this model's paths, with its Béziers' pieces
    /// taken from those already made.
    #[must_use]
    pub fn chain(&self, path: &ExportPath) -> locus_stroke::Chain {
        chain_with(path, &self.pieces)
    }
    #[must_use]
    pub fn bounds(&self) -> Option<Aabb> {
        if self.frame.is_some() {
            return self.frame;
        }
        self.layers
            .iter()
            .flat_map(|l| &l.paths)
            .chain(self.fill_paths())
            .filter_map(ExportPath::bbox)
            .reduce(Aabb::union)
    }

    /// The fills' outlines: what bounds a fill whose outline is hidden
    /// (#698), which no layer path covers.
    fn fill_paths(&self) -> impl Iterator<Item = &ExportPath> {
        self.fills.iter().flat_map(|f| &f.paths)
    }

    /// What is drawn, ignoring the frame: each path's bounds grown by its
    /// stroke's reach, caps and miters included (#450, #428), so a thick
    /// stroke is not cut off at the page edge.
    #[must_use]
    pub fn visual_bounds(&self) -> Option<Aabb> {
        self.layers
            .iter()
            .flat_map(|l| l.paths.iter().map(move |p| (l, p)))
            .filter_map(|(l, p)| l.drawn_box(p))
            .chain(self.fill_paths().filter_map(ExportPath::bbox))
            .reduce(Aabb::union)
    }

    /// The page the writers draw on, as `(anchor, page)` (#450). Coordinates
    /// are measured from the anchor: the frame when there is one (the #443
    /// bed, or the per-layer frame), else the visual bounds. The page is the
    /// anchor grown to everything drawn, so padding for a stroke never moves
    /// the anchor: SVG writes it as a negative `viewBox` origin, PDF as its
    /// `MediaBox` origin.
    #[must_use]
    pub fn page(&self) -> Option<(Aabb, Aabb)> {
        match (self.frame, self.visual_bounds()) {
            (Some(f), Some(v)) => Some((f, f.union(v))),
            (Some(f), None) => Some((f, f)),
            (None, Some(v)) => Some((v, v)),
            (None, None) => None,
        }
    }

    /// Only the geometry of `keep` (an export of the selection, #332): each
    /// layer keeps the segments drawn from those entities, chained again.
    /// The frame is dropped, so the bounds are the selection's.
    #[must_use]
    pub fn only(&self, keep: &std::collections::BTreeSet<EntityId>) -> ExportModel {
        // A result (#602) goes with any of its sources.
        let kept = |e: &EntityId| {
            keep.contains(e)
                || self
                    .results
                    .get(e)
                    .is_some_and(|src| src.iter().any(|s| keep.contains(s)))
        };
        let layers = self
            .layers
            .iter()
            .map(|l| {
                let segs: Vec<PathSeg> = l
                    .paths
                    .iter()
                    .flat_map(|p| p.segs.iter())
                    .filter(|s| kept(&s.entity))
                    .cloned()
                    .collect();
                let mut out = l.clone();
                out.paths = l.chain(segs);
                out.holes.retain(|g| {
                    g.first()
                        .and_then(|p| p.segs.first())
                        .is_some_and(|s| kept(&s.entity))
                });
                out.hole_notes.retain(|n| n.entities.iter().any(&kept));
                out.dot_fills.retain(|d| d.entities.iter().all(&kept));
                out.dot_notes.retain(|n| n.entities.iter().any(&kept));
                out.degenerate.retain(|e| keep.contains(e));
                for u in &mut out.unstroked {
                    u.entities.retain(&kept);
                }
                out.unstroked.retain(|u| !u.entities.is_empty());
                out
            })
            .collect();
        let fills = self
            .fills
            .iter()
            .filter(|f| {
                f.paths
                    .iter()
                    .flat_map(|p| &p.segs)
                    .all(|s| kept(&s.entity))
            })
            .cloned()
            .collect();
        let lost = self
            .lost
            .iter()
            .filter(|f| f.entities.iter().all(&kept))
            .cloned()
            .collect();
        ExportModel {
            layers,
            fills,
            lost,
            frame: None,
            results: self.results.clone(),
            pieces: self.pieces.clone(),
            too_dense: self
                .too_dense
                .iter()
                .filter(|t| t.1.iter().any(|e| keep.contains(e)))
                .cloned()
                .collect(),
            too_many_dots: self
                .too_many_dots
                .iter()
                .filter(|t| t.1.iter().any(|e| keep.contains(e)))
                .cloned()
                .collect(),
            halftones_dropped: self
                .halftones_dropped
                .iter()
                .filter(|f| f.entities.iter().any(|e| keep.contains(e)))
                .cloned()
                .collect(),
        }
    }

    /// Put each layer's holes in its paths, before everything else: they are
    /// inside their outlines, and nothing is inside them (SPEC §8). Each
    /// region's are already in rows gone back and forth; the regions are
    /// taken nearest first, from whichever end is nearer.
    pub fn place_holes(&mut self) {
        let mut pen = Vec2::ZERO;
        for l in &mut self.layers {
            let mut regions = std::mem::take(&mut l.holes);
            regions.retain(|g| !g.is_empty());
            let mut paths = Vec::new();
            while let Some((i, backwards)) = regions
                .iter()
                .enumerate()
                .flat_map(|(i, g)| {
                    [(i, false, g.first()), (i, true, g.last())]
                        .into_iter()
                        .filter_map(|(i, back, p)| Some((pen.distance(p?.start()), i, back)))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, i, back)| (i, back))
            {
                let mut region = regions.remove(i);
                if backwards {
                    region.reverse();
                }
                for mut hole in region {
                    start_near(&mut hole, pen);
                    pen = hole.end();
                    paths.push(hole);
                }
            }
            paths.append(&mut l.paths);
            pen = paths.last().map_or(pen, ExportPath::end);
            l.paths = paths;
        }
    }

    /// A pen plotter draws its Draw layers' dots with the pen (#1043), so
    /// they are not fills of the file, and not missing from it.
    pub fn pen_halftones(&mut self) {
        let drawn: BTreeSet<LayerId> = self
            .layers
            .iter()
            .filter(|l| matches!(l.operation, Operation::Draw))
            .map(|l| l.id)
            .collect();
        self.fills
            .retain(|f| f.halftone.is_none() || !drawn.contains(&f.layer));
    }

    /// Take the halftone fills out, for a file that can't have them yet
    /// (#1043), remembering them so the export says so.
    pub fn drop_halftones(&mut self) {
        let dropped = &mut self.halftones_dropped;
        self.fills.retain(|f| {
            if f.halftone.is_none() {
                return true;
            }
            dropped.push(LostFill {
                layer: f.layer,
                entities: f.paths.iter().flat_map(ExportPath::entities).collect(),
                halftone: true,
            });
            false
        });
    }

    /// The halftone areas a `format` file won't have, counted by layer in
    /// file order: those a machine profile dropped, and, in a format that
    /// holds lines only, the rest. (A layer that isn't a Draw layer is in
    /// [`lost_fills`](Self::lost_fills), like any fill.)
    #[must_use]
    pub fn lost_halftones(
        &self,
        format: &str,
        keep: Option<&std::collections::BTreeSet<EntityId>>,
    ) -> Vec<(LayerId, usize)> {
        let part = keep.map(|k| self.only(k));
        let m = part.as_ref().unwrap_or(self);
        let lines_only = !matches!(format, "svg" | "pdf" | "png");
        self.layers
            .iter()
            .map(|l| {
                let dropped = m.halftones_dropped.iter().filter(|f| f.layer == l.id);
                let unwritten = m
                    .fills
                    .iter()
                    .filter(|f| lines_only && f.layer == l.id && f.halftone.is_some());
                (l.id, dropped.count() + unwritten.count())
            })
            .filter(|(_, n)| *n > 0)
            .collect()
    }

    /// The coloured areas of exported layers that the file won't have
    /// (#889), counted by layer in file order: their layer isn't a Draw
    /// layer, so SPEC §7 writes no fill. `keep`: an export of those entities.
    #[must_use]
    pub fn lost_fills(
        &self,
        keep: Option<&std::collections::BTreeSet<EntityId>>,
    ) -> Vec<(LayerId, usize)> {
        let part = keep.map(|k| self.only(k));
        let lost = &part.as_ref().unwrap_or(self).lost;
        self.layers
            .iter()
            .map(|l| (l.id, lost.iter().filter(|f| f.layer == l.id).count()))
            .filter(|(_, n)| *n > 0)
            .collect()
    }

    /// What a `format` file won't have of the fills, a sentence for each
    /// layer: halftones ([`lost_halftones`](Self::lost_halftones)), then
    /// colours ([`lost_fills`](Self::lost_fills)). The app and MCP both say
    /// these. `written`: the file exists, so it doesn't rather than won't.
    #[must_use]
    pub fn left_out(
        &self,
        format: &str,
        keep: Option<&std::collections::BTreeSet<EntityId>>,
        written: bool,
    ) -> Vec<LeftOutNote> {
        let part = keep.map(|k| self.only(k));
        let m = part.as_ref().unwrap_or(self);
        let outlines = |id: LayerId| -> Vec<EntityId> {
            let mut all: Vec<EntityId> = m
                .halftones_dropped
                .iter()
                .filter(|f| f.layer == id)
                .flat_map(|f| f.entities.iter().copied())
                .collect();
            // (Those a lines-only format leaves are still among the fills.)
            all.extend(
                m.fills
                    .iter()
                    .filter(|f| f.layer == id && f.halftone.is_some())
                    .flat_map(|f| f.paths.iter().flat_map(ExportPath::entities)),
            );
            all
        };
        let halftones = self
            .lost_halftones(format, keep)
            .into_iter()
            .filter_map(|(id, n)| {
                let l = self.layers.iter().find(|l| l.id == id)?;
                let areas = if n == 1 { "halftone" } else { "halftones" };
                let have = match (written, n) {
                    (false, _) => "won't be",
                    (true, 1) => "isn't",
                    (true, _) => "aren't",
                };
                Some(LeftOutNote {
                    layer: id,
                    halftone: true,
                    entities: outlines(id),
                    message: format!(
                        "{n} {areas} on {} {have} in the file. Halftones go out in SVG, PDF \
                         and PNG, and a pen plotter draws their dots.",
                        l.name
                    ),
                })
            });
        // DXF and HPGL hold lines only, so Draw wouldn't keep a colour there.
        let lines_only = !matches!(format, "svg" | "pdf" | "png");
        // Areas of a layer that gets no fills, halftones apart.
        let others = |id: LayerId, halftone: bool| {
            m.lost
                .iter()
                .filter(|f| f.layer == id && f.halftone == halftone)
                .count()
        };
        let unfilled = self.layers.iter().flat_map(|l| {
            let tick = matches!(l.operation, Operation::Cut(_) | Operation::DragKnife(_));
            let note = |halftone, message| LeftOutNote {
                layer: l.id,
                halftone,
                entities: m
                    .lost
                    .iter()
                    .filter(|f| f.layer == l.id && f.halftone == halftone)
                    .flat_map(|f| f.entities.iter().copied())
                    .collect(),
                message,
            };
            let dots = others(l.id, true);
            let dots = (dots > 0).then(|| {
                let (areas, their) = if dots == 1 {
                    ("halftone", "its dots")
                } else {
                    ("halftones", "their dots")
                };
                let have = match (written, dots) {
                    (false, _) => "won't have",
                    (true, 1) => "doesn't have",
                    (true, _) => "don't have",
                };
                let way = match (tick, lines_only) {
                    (true, false) => {
                        "only the outline is cut. Tick Cut dots out as holes to cut them, or \
                         change the layer to Draw to export the colour."
                            .to_owned()
                    }
                    (true, true) => {
                        "only the outline is cut. Tick Cut dots out as holes to cut them."
                            .to_owned()
                    }
                    // Draw wouldn't keep them in a lines-only file.
                    (false, true) => "only the outline is there.".to_owned(),
                    (false, false) => format!(
                        "because the layer is {}. To export them, change the layer to Draw.",
                        l.operation.kind().name()
                    ),
                };
                let join = if tick { ":" } else { "," };
                note(
                    true,
                    format!(
                        "{dots} {areas} on {} {have} {their} in the file{join} {way}",
                        l.name
                    ),
                )
            });
            let n = others(l.id, false);
            let colour = (n > 0 && !lines_only).then(|| {
                let (areas, their) = if n == 1 {
                    ("coloured area", "its colour")
                } else {
                    ("coloured areas", "their colours")
                };
                let have = match (written, n) {
                    (false, _) => "won't have",
                    (true, 1) => "doesn't have",
                    (true, _) => "don't have",
                };
                note(
                    false,
                    format!(
                        "{n} {areas} on {} {have} {their} in the file, because the layer is {}. \
                         To export a colour, change the layer to Draw.",
                        l.name,
                        l.operation.kind().name()
                    ),
                )
            });
            dots.into_iter().chain(colour)
        });
        halftones.chain(unfilled).collect()
    }

    /// Nothing to write: no paths, and no fills (a fill whose outline is
    /// hidden, #698, still is something).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.layers.iter().all(|l| l.paths.is_empty()) && self.fills.is_empty()
    }

    /// This model with dashed Draw-layer paths split into one path per dash
    /// (#427): every dash for writers without dashes (DXF, plugins such as
    /// HPGL: one pen-down per dash), or only corner-aligned ones for SVG,
    /// PDF and PNG, which draw exact dashes natively.
    #[must_use]
    pub fn dashes_as_paths(&self, corners_only: bool) -> ExportModel {
        // Writers without dashes have no fills either, so a hatched gradient
        // is lines.
        self.split(corners_only, !corners_only)
    }

    /// The strokes `profile`'s format draws (#572): every dash and extra
    /// stroke, and a hatched gradient's lines where the format has no fills.
    /// Machine preview shows this, and the lines-only writers start from the
    /// same split, so they can't disagree. Without a profile, as for SVG.
    #[must_use]
    pub fn as_written(&self, profile: Option<&crate::profile::MachineProfile>) -> ExportModel {
        self.split(false, profile.is_some_and(|p| !p.keeps_fills()))
    }

    fn split(&self, corners_only: bool, hatch: bool) -> ExportModel {
        let mut m = self.with_extra_strokes();
        if hatch {
            m.drop_halftones();
            m.hatch_fills(true);
        }
        for l in &mut m.layers {
            if !l.uses_object_style() {
                continue;
            }
            let mut out = Vec::new();
            for p in std::mem::take(&mut l.paths) {
                let line = l.paint(&p).line;
                // A lines-only writer draws an artwork brush's outlines
                // (#431): the path alone would say nothing of it.
                if !corners_only
                    && line.draws_artwork()
                    && let Some(outlines) = l.outline(&p)
                {
                    let paint = Paint {
                        width: 0.0,
                        line: LineStyle::default(),
                        ..l.paint(&p)
                    };
                    out.extend(outlines.into_iter().map(|o| ExportPath {
                        paint: Some(paint.clone()),
                        ..o
                    }));
                    continue;
                }
                // A visual writer draws a profiled stroke's dashes in its
                // outline (#426): each dash takes its part of the profile.
                let split = line
                    .dash
                    .is_some_and(|d| !corners_only || d.align == locus_stroke::DashAlign::Corners)
                    && !(corners_only && line.shaped());
                match split.then(|| l.dash_paths(&p)).flatten() {
                    Some(ds) => out.extend(ds),
                    None => out.push(p),
                }
            }
            l.paths = out;
        }
        m
    }

    /// Draw every hatched gradient's lines (#436) as paths of its layer,
    /// before the layer's own, in place of the fill: every one, or only those
    /// set to lines in every format (#599).
    pub fn hatch_fills(&mut self, all: bool) {
        self.hatch_fills_keeping(all, false);
    }

    /// [`hatch_fills`](Self::hatch_fills), optionally leaving each gradient
    /// in place under its lines (#649 "Both").
    fn hatch_fills_keeping(&mut self, all: bool, keep: bool) {
        let mut lined = std::collections::BTreeSet::new();
        for (i, f) in self.fills.iter_mut().enumerate() {
            let always = f.gradient.as_ref().is_some_and(|(g, _)| g.hatch_always);
            if f.hatch.is_empty() || !(all || always) {
                continue;
            }
            let Some(l) = self.layers.iter_mut().find(|l| l.id == f.layer) else {
                continue;
            };
            let mut lines = if keep {
                f.hatch.clone()
            } else {
                std::mem::take(&mut f.hatch)
            };
            // Plain lines in the object's pen: no dashes or extra strokes.
            for p in &mut lines {
                p.paint = Some(Paint {
                    hatch: true,
                    line: LineStyle::default(),
                    ..l.paint(p)
                });
            }
            if !keep {
                lined.insert(i);
            }
            lines.append(&mut l.paths);
            l.paths = lines;
        }
        let mut i = 0;
        self.fills.retain(|_| {
            i += 1;
            !lined.contains(&(i - 1))
        });
    }

    /// [`hatch_fills`](Self::hatch_fills) for a file's "Gradients as"
    /// choice (#649): as the file says per gradient, as the hatch lines each
    /// one's own settings give (the lines the Machine view shows, #620), or
    /// both, the lines over the gradient. A pen plotter has no fills, so it
    /// always gets lines. Returns how many gradients have no hatch settings
    /// and so stay gradients; one too dense to hatch is already reported
    /// (#620).
    pub fn hatch_fills_as(&mut self, plotter: bool, mode: GradientsAs) -> usize {
        match mode {
            GradientsAs::Gradient => {
                self.hatch_fills(plotter);
                0
            }
            GradientsAs::Lines | GradientsAs::Both => {
                let none = self.without_hatch_settings();
                self.hatch_fills_keeping(true, !plotter && mode == GradientsAs::Both);
                none
            }
        }
    }

    /// Gradients that can't be hatched because they have no hatch settings.
    #[must_use]
    pub fn without_hatch_settings(&self) -> usize {
        use locus_doc::gradient::GradientMachine;
        self.fills
            .iter()
            .filter(|f| {
                f.gradient
                    .as_ref()
                    .is_some_and(|(g, _)| !matches!(g.machine, GradientMachine::Hatch { .. }))
            })
            .count()
    }

    /// This model with every Draw-layer path's extra strokes (#429) added as
    /// paths of their own, after the path, in paint order.
    #[must_use]
    pub fn with_extra_strokes(&self) -> ExportModel {
        let mut m = self.clone();
        for l in &mut m.layers {
            if !l.uses_object_style() {
                continue;
            }
            let mut out = Vec::new();
            for p in std::mem::take(&mut l.paths) {
                let extra = if p.paint.is_none() {
                    l.extra_stroke_paths(&p)
                } else {
                    Vec::new()
                };
                out.extend(l.art_colour_paths(p));
                out.extend(extra);
            }
            l.paths = out;
        }
        m
    }

    /// Move every path (and the frame) by `d`, mm: the job placement (#443).
    pub fn translate(&mut self, d: Vec2) {
        for seg in self
            .layers
            .iter_mut()
            .flat_map(|l| {
                let holes = l.holes.iter_mut().flatten();
                l.paths.iter_mut().chain(l.edges.iter_mut()).chain(holes)
            })
            .flat_map(|p| p.segs.iter_mut())
        {
            seg.shape = translated(seg.shape, d);
        }
        for seg in self
            .fills
            .iter_mut()
            .flat_map(|f| {
                f.paths
                    .iter_mut()
                    .chain(f.hatch.iter_mut())
                    .chain(f.halftone.iter_mut().flatten())
            })
            .flat_map(|p| p.segs.iter_mut())
        {
            seg.shape = translated(seg.shape, d);
        }
        // A gradient's frame moves with its region (#436).
        for f in &mut self.fills {
            if let Some((_, frame)) = &mut f.gradient {
                frame.origin += d;
            }
        }
        if let Some(f) = &mut self.frame {
            *f = Aabb::from_points(f.min + d, f.max + d);
        }
    }
}

/// Is this layer written at all? (SPEC §7, §8: export-disabled and Reference
/// layers are never exported.)
fn layer_exported(layer: &locus_doc::Layer) -> bool {
    layer.export_enabled && layer.operation.is_exportable()
}

/// Collect exportable geometry per layer and chain it into paths.
///
/// Skipped: construction geometry, bare points, export-disabled and Reference layers, and
/// geometry that references a missing point (an exporter must not panic on a
/// document it did not validate). Layers with nothing to write are omitted.
#[must_use]
pub fn collect(doc: &Document) -> ExportModel {
    collect_searched(doc).0
}

/// [`collect`], with the regions it searched the whole drawing for when it
/// needed any (#811).
pub(crate) fn collect_searched(doc: &Document) -> (ExportModel, Option<Vec<locus_region::Region>>) {
    // A hidden layer that is exported is read as a shown one (#1064). The
    // regions of that copy aren't the drawing's, so aren't handed back.
    let shown = locus_doc::for_export::for_export(doc);
    let searched = OnceCell::new();
    let model = collect_by(shown.as_ref().unwrap_or(doc), None, &searched);
    (model, searched.into_inner().filter(|_| shown.is_none()))
}

/// The visible layers as the canvas draws them (#459): whatever their
/// operation and Export switch, each with its objects' styles and fills.
/// `regions`, `fills` and `knocked` are the sketch's, so nothing is detected
/// again ([`locus_doc::Sketcher`]).
#[must_use]
pub fn collect_visible(
    doc: &Document,
    regions: &[locus_region::Region],
    fills: &[Option<locus_doc::region_fill::RegionFill>],
    knocked: &[Option<locus_region::Area>],
) -> ExportModel {
    let drawn = Drawn {
        regions,
        fills,
        knocked,
    };
    collect_by(doc, Some(&drawn), &OnceCell::new())
}

/// The sketch's regions, for [`collect_visible`].
struct Drawn<'a> {
    regions: &'a [locus_region::Region],
    fills: &'a [Option<locus_doc::region_fill::RegionFill>],
    knocked: &'a [Option<locus_region::Area>],
}

fn collect_by(
    doc: &Document,
    drawn: Option<&Drawn<'_>>,
    searched: &OnceCell<Vec<locus_region::Region>>,
) -> ExportModel {
    let mut layers: Vec<(ExportLayer, Vec<PathSeg>)> = doc
        .layers()
        .iter()
        .filter(|(_, l)| match drawn {
            None => layer_exported(l),
            Some(_) => l.visible && l.operation.is_exportable(),
        })
        .map(|(id, l)| {
            let mut el = ExportLayer::new(*id, l.name.clone(), l.colour, l.operation);
            el.stroke_styles = l.stroke_styles;
            el.plot_fill = l.plot_fill;
            el.covers_below = l.covers_below();
            el.machine = l.operation != Operation::Draw;
            if el.uses_object_style() {
                el.blend = l.blend;
                el.opacity = l.opacity.clamp(0.0, 1.0);
            }
            if drawn.is_some() {
                el.operation = Operation::Draw;
            }
            (el, Vec::new())
        })
        .collect();
    layers.sort_by_key(|(l, _)| {
        let order = doc.layer(l.id).map_or(0, |d| d.export_order);
        (order, l.id.get())
    });
    // Strokes painted as one where a path's style changes (#619).
    let merged = doc.merged_strokes(&doc.strokes());
    if !merged.is_empty() {
        for (l, _) in &mut layers {
            l.merged = merged
                .iter()
                .filter(|(id, _)| doc.entity(**id).is_some_and(|e| e.layer == l.id))
                .map(|(id, g)| (*id, *g))
                .collect();
        }
    }

    // Booleans' results (#602): their sources are left out, their loops
    // go in. Regions are only built when some boolean has a result.
    let (regions, replaced) = if doc.booleans().values().any(|b| b.result.is_some()) {
        let rs: &[locus_region::Region] = match drawn {
            Some(d) => d.regions,
            None => searched.get_or_init(|| locus_doc::regions::regions(doc)),
        };
        (Some(rs), locus_doc::boolean::replaced(doc, rs))
    } else {
        (
            drawn.map(|d| d.regions),
            locus_doc::boolean::Replaced::default(),
        )
    };
    for b in doc.booleans().values() {
        let Some(rs) = regions else { break };
        if b.op != locus_region::BoolOp::Intersect
            || b.result.is_none()
            || !b.evaluate(rs, &[]).is_ok_and(|a| a.is_empty())
        {
            continue;
        }
        let layer = b
            .targets
            .first()
            .and_then(|k| locus_doc::regions::key_layer(doc, k));
        if let Some((l, _)) = layers.iter_mut().find(|(l, _)| Some(l.id) == layer) {
            let curves: BTreeSet<u64> = b
                .targets
                .iter()
                .chain(&b.tools)
                .flat_map(|k| k.bounds.iter().copied())
                .collect();
            l.empty_intersects.push(
                curves
                    .into_iter()
                    .map(EntityId::new)
                    .filter(|e| doc.entity(*e).is_some())
                    .collect(),
            );
        }
    }
    // A broken boolean replaces nothing, and the file is all that tells.
    for id in regions.map_or_else(Vec::new, |rs| locus_doc::boolean::broken(doc, rs)) {
        let Some(b) = doc.boolean(id) else {
            continue;
        };
        let layer = b
            .targets
            .first()
            .and_then(|k| locus_doc::regions::key_layer(doc, k));
        if let Some((l, _)) = layers.iter_mut().find(|(l, _)| Some(l.id) == layer) {
            let curves: BTreeSet<u64> = b
                .targets
                .iter()
                .chain(&b.tools)
                .flat_map(|k| k.bounds.iter().copied())
                .collect();
            l.broken_booleans.push(BrokenBoolean {
                op: b.op,
                keep_sources: b.result.as_ref().is_some_and(|r| r.keep_sources),
                entities: curves
                    .into_iter()
                    .map(EntityId::new)
                    .filter(|e| doc.entity(*e).is_some())
                    .collect(),
            });
        }
    }
    // Files before v54 stored no picks, so nothing of theirs is removed.
    for b in doc.booleans().values() {
        let unknown = b.picked.is_none()
            && b.result.as_ref().is_some_and(|r| !r.keep_sources)
            && b.follow.as_ref().is_none_or(|f| {
                let mut all = f.targets.iter().chain(&f.tools);
                all.any(|s| matches!(s, locus_doc::follow::Source::Region(_)))
            });
        let keys = || b.targets.iter().chain(&b.tools);
        if !unknown || !keys().any(|k| replaced.regions.contains(k)) {
            continue;
        }
        let layer = b
            .targets
            .first()
            .and_then(|k| locus_doc::regions::key_layer(doc, k));
        if let Some((l, _)) = layers.iter_mut().find(|(l, _)| Some(l.id) == layer) {
            let curves: BTreeSet<u64> = keys().flat_map(|k| k.bounds.iter().copied()).collect();
            l.old_booleans.push(
                curves
                    .into_iter()
                    .map(EntityId::new)
                    .filter(|e| doc.entity(*e).is_some())
                    .collect(),
            );
        }
    }
    for (id, stretch) in &replaced.closing {
        if let Some((l, _)) = layers.iter_mut().find(|(l, _)| l.id == *id) {
            l.closing.push(Shape::from(*stretch));
        }
    }
    for m in &replaced.met {
        if let Some((l, _)) = layers.iter_mut().find(|(l, _)| l.id == m.layer) {
            l.under_results.push((m.entities.clone(), m.base.clone()));
            let tag = BTreeSet::from([EntityId::new(m.boolean.get())]);
            l.under_results.push((tag, m.base.clone()));
        }
    }
    let mut results = BTreeMap::new();
    let mut text_paths: Vec<(locus_doc::LayerId, ExportPath)> = Vec::new();
    if let Some(rs) = regions.filter(|_| doc.booleans().values().any(|b| b.result.is_some())) {
        add_results(
            doc,
            rs,
            &replaced,
            &mut layers,
            &mut text_paths,
            &mut results,
        );
    }
    let mut hidden: BTreeMap<LayerId, Vec<PathSeg>> = BTreeMap::new();
    for (eid, e) in doc.entities().iter() {
        if e.construction || replaced.curves.contains(&eid) {
            continue;
        }
        if !matches!(e.geom, Geom::Point { .. })
            && !e.style.is_default()
            && let Some((layer, _)) = layers.iter_mut().find(|(l, _)| l.id == e.layer)
        {
            layer.styles.insert(eid, doc.drawn_style(e));
        }
        if matches!(e.geom, Geom::Text { .. }) {
            if e.style.stroke_off {
                if let Some((layer, _)) = layers.iter_mut().find(|(l, _)| l.id == e.layer) {
                    layer.unstroked.push(Unstroked::new(vec![eid]));
                    if let Some(geom) = doc.text_geometry(eid) {
                        let contours = geom.contours.iter().filter_map(|c| text_path(eid, c));
                        layer.hidden_loops.extend(contours.filter(|p| p.closed));
                    }
                }
                continue;
            }
            // Text exports as the geometry cached in the document (SPEC §9,
            // §10), so it needs no font. Each contour is already an ordered
            // path, so it bypasses `chain`, which could fuse touching glyphs.
            if let Some(geom) = doc.text_geometry(eid)
                && layers.iter().any(|(l, _)| l.id == e.layer)
            {
                text_paths.extend(
                    geom.contours
                        .iter()
                        .filter_map(|c| text_path(eid, c))
                        .map(|p| (e.layer, p)),
                );
            }
            continue;
        }
        // What booleans left of it (#866), or all of it.
        let shapes: Vec<Shape> = if let Some(left) = replaced.kept.get(&eid) {
            left.iter().copied().map(Shape::from).collect()
        } else {
            let shape = match &e.geom {
                Geom::Point { .. } | Geom::Text { .. } => continue,
                Geom::Line { .. } => doc.line(eid).map(Shape::Line),
                Geom::Circle { .. } => doc.circle(eid).map(Shape::Circle),
                Geom::Arc { .. } => doc.arc(eid).map(Shape::Arc),
                Geom::Bezier { .. } => doc.cubic(eid).map(Shape::Cubic),
            };
            shape.into_iter().collect()
        };
        for shape in shapes {
            let Some((layer, segs)) = layers.iter_mut().find(|(l, _)| l.id == e.layer) else {
                continue;
            };
            if shape.is_degenerate()
                || !shape.bbox().min.is_finite()
                || !shape.bbox().max.is_finite()
            {
                layer.degenerate.push(eid);
            } else {
                let seg = PathSeg {
                    entity: eid,
                    shape,
                    reversed: false,
                };
                // A hidden outline isn't written (#698); it still bounds its fill.
                if e.style.stroke_off {
                    hidden.entry(e.layer).or_default().push(seg);
                } else {
                    segs.push(seg);
                }
            }
        }
    }
    for (layer, segs) in &mut layers {
        let Some(hidden) = hidden.remove(&layer.id) else {
            continue;
        };
        if matches!(layer.operation, Operation::Engrave(_)) {
            layer.hidden_loops.extend(hidden_loops(&hidden, segs));
        }
        layer.unstroked.extend(hidden_shapes(hidden, segs));
    }

    let mut layers: Vec<ExportLayer> = layers
        .into_iter()
        .filter_map(|(mut l, segs)| {
            l.paths = l.chain(segs);
            let id = l.id;
            l.paths.extend(
                text_paths
                    .iter()
                    .filter(|(layer, _)| *layer == id)
                    .map(|(_, p)| p.clone()),
            );
            // A layer of hidden outlines stays for their fills (#698).
            (!l.paths.is_empty() || !l.degenerate.is_empty() || !l.unstroked.is_empty())
                .then_some(l)
        })
        .collect();
    let mut too_dense = Vec::new();
    let mut lost = Vec::new();
    let mut too_many_dots = Vec::new();
    let fills = collect_fills(
        doc,
        &mut layers,
        drawn,
        regions,
        &replaced,
        &mut Unwritten {
            too_dense: &mut too_dense,
            lost: &mut lost,
            too_many_dots: &mut too_many_dots,
        },
        searched,
    );
    for l in &mut layers {
        fill_reach(l, &fills);
    }
    ExportModel {
        layers,
        fills,
        lost,
        too_dense,
        too_many_dots,
        results,
        ..Default::default()
    }
}

/// Hidden outlines (#698) by shape: each connected run of `hidden`. A run that
/// doesn't close and meets a drawn curve is part of that curve's shape.
fn hidden_shapes(hidden: Vec<PathSeg>, drawn: &[PathSeg]) -> Vec<Unstroked> {
    chain(hidden)
        .into_iter()
        .map(|p| {
            let ends = match (p.closed, p.segs.first(), p.segs.last()) {
                (false, Some(a), Some(b)) => vec![a.start(), b.end()],
                _ => Vec::new(),
            };
            let meets = drawn
                .iter()
                .filter_map(|s| s.shape.ends())
                .any(|(a, b)| ends.iter().any(|&e| near(a, e) || near(b, e)));
            Unstroked {
                reach: if meets { Reach::Lines } else { Reach::Nothing },
                ..Unstroked::new(p.entities())
            }
        })
        .collect()
}

/// The closed outlines some of whose curves are `hidden` (#698): those that
/// close by themselves, then those the `drawn` curves complete.
fn hidden_loops(hidden: &[PathSeg], drawn: &[PathSeg]) -> Vec<ExportPath> {
    let (mut out, open): (Vec<_>, Vec<_>) =
        chain(hidden.to_vec()).into_iter().partition(|p| p.closed);
    if open.is_empty() {
        return out;
    }
    let parts: BTreeSet<EntityId> = open.iter().flat_map(ExportPath::entities).collect();
    // A drawn outline that closes is a shape of its own.
    let rest = chain(drawn.to_vec()).into_iter().filter(|p| !p.closed);
    let segs = open.into_iter().chain(rest).flat_map(|p| p.segs).collect();
    out.extend(
        chain(segs)
            .into_iter()
            .filter(|p| p.closed && p.entities().iter().any(|e| parts.contains(e))),
    );
    out
}

/// What each hidden outline's fill still writes (#698).
fn fill_reach(layer: &mut ExportLayer, fills: &[ExportFill]) {
    if layer.unstroked.is_empty() {
        return;
    }
    let (mut lines, mut filled) = (BTreeSet::new(), BTreeSet::new());
    for f in fills.iter().filter(|f| f.layer == layer.id) {
        let to = if f.hatch.is_empty() {
            &mut filled
        } else {
            &mut lines
        };
        to.extend(f.paths.iter().flat_map(|p| &p.segs).map(|s| s.entity));
    }
    // An Engrave layer engraves a gradient's hatch, unless it keeps to lines.
    if engraves_hatch(&layer.operation) {
        lines.extend(
            layer
                .gradient_areas
                .iter()
                .filter(|a| !a.hatch.is_empty())
                .flat_map(|a| &a.loops)
                .flat_map(|l| &l.edges)
                .map(|e| EntityId::new(e.source)),
        );
    }
    for u in &mut layer.unstroked {
        let any = |of: &BTreeSet<EntityId>| u.entities.iter().any(|e| of.contains(e));
        if any(&lines) {
            u.reach = Reach::Lines;
        } else if u.reach == Reach::Nothing && any(&filled) {
            u.reach = Reach::Fill;
        }
    }
}

/// Each boolean result region (#602) as closed paths on its layer, drawn
/// with the result's style. Its segments carry the boolean's ID, which no
/// entity has, so styles and dashes apply to it as to one object; `results`
/// maps it to the source entities.
fn add_results(
    doc: &Document,
    regions: &[locus_region::Region],
    replaced: &locus_doc::boolean::Replaced,
    layers: &mut [(ExportLayer, Vec<PathSeg>)],
    out: &mut Vec<(LayerId, ExportPath)>,
    results: &mut BTreeMap<EntityId, Vec<EntityId>>,
) {
    let covering = locus_doc::holes::covering(doc, regions);
    for (i, r) in regions.iter().enumerate() {
        let Some(id) = locus_doc::boolean::result_of(doc, &r.key) else {
            continue;
        };
        let Some(style) = doc
            .boolean(id)
            .and_then(|b| b.result.as_ref())
            .map(|res| doc.resolved(res.style.clone()))
        else {
            continue;
        };
        let Some(layer) = locus_doc::regions::layer_of(doc, r) else {
            continue;
        };
        let Some((l, _)) = layers.iter_mut().find(|(l, _)| l.id == layer) else {
            continue;
        };
        let tag = EntityId::new(id.get());
        if replaced.met.iter().any(|m| m.boolean == id) {
            match covering.get(&i) {
                Some(all) => l.result_loops.extend(all.loops.iter().cloned()),
                None => l
                    .result_loops
                    .extend(std::iter::once(&r.outer).chain(&r.holes).cloned()),
            }
        }
        // Its outline can be hidden like an object's (#698).
        let off = style.stroke_off;
        if !style.is_default() {
            l.styles.insert(tag, style);
        }
        let sources = results.entry(tag).or_default();
        for lp in std::iter::once(&r.outer).chain(&r.holes) {
            sources.extend(lp.edges.iter().map(|e| EntityId::new(e.source)));
            for mut p in result_paths(doc, replaced, id, lp) {
                for s in &mut p.segs {
                    s.entity = tag;
                }
                if !off {
                    out.push((layer, p));
                } else if p.closed {
                    l.hidden_loops.push(p);
                }
            }
        }
        if off && !l.unstroked.iter().any(|u| u.entities == [tag]) {
            l.unstroked.push(Unstroked::new(vec![tag]));
        }
        sources.sort_unstable();
        sources.dedup();
    }
}

/// Machine layers set to **Styled** (#428, ADR 0019 decision 4) cut, score
/// or engrave the strokes of each object with a line style instead of its
/// centreline: dashes perforate, extra strokes cut in parallel. Plain
/// objects, however wide, keep their centreline (owner, 2026-11-25).
/// Centreline layers, Draw and Reference layers are left alone. A path
/// whose outline can't be built keeps its centreline.
pub fn apply_stroke_styles(model: &mut ExportModel) {
    for layer in &mut model.layers {
        let machine = matches!(
            layer.operation,
            Operation::Cut(_) | Operation::Score | Operation::Engrave(_) | Operation::DragKnife(_)
        );
        if !machine || layer.stroke_styles != StrokeStyles::Styled {
            continue;
        }
        let mut out = Vec::new();
        for p in std::mem::take(&mut layer.paths) {
            let st = p
                .segs
                .first()
                .map_or_else(Style::default, |s| layer.style_of(s.entity));
            // Only line styles (dashes, extra strokes) make an object follow
            // its strokes; a plain object, however wide, cuts its centreline
            // once (owner decision 2026-11-25). Expand to geometry's result is
            // plain, so it isn't outlined a second time (#504).
            if !st.line.machine_styled() {
                out.push(p);
                continue;
            }
            // Extra strokes become parallel cuts or marks (#429), each
            // dashed if it is; dashes become separate cuts (a perforation,
            // #427); otherwise the stroke's outline.
            let styled = if !st.line.extra.is_empty() {
                styled_strokes(&p, &st)
            } else {
                own_stroke(&p, st.width, &st.line)
            };
            match styled {
                Some(paths) if !paths.is_empty() => out.extend(paths),
                _ => out.push(p),
            }
        }
        layer.paths = out;
    }
}

/// One stroke of a Styled machine layer: a width profile's outline (its
/// dashes included, each with its part of the profile), one open path per
/// dash, or the outline of a plain stroke.
fn own_stroke(path: &ExportPath, width: f64, line: &LineStyle) -> Option<Vec<ExportPath>> {
    if line.dash.is_some() && !line.shaped() {
        dash_runs(path, line)
    } else {
        outline_paths(path, width, line)
    }
}

/// The dashes of `path` under `line`, as open centreline paths.
fn dash_runs(path: &ExportPath, line: &LineStyle) -> Option<Vec<ExportPath>> {
    let entity = path.segs.first()?.entity;
    let d = line.dash?;
    let runs =
        locus_stroke::dashes(&path_chain(path), &d, &locus_stroke::Limits::default()).ok()?;
    Some(
        runs.iter()
            .filter(|c| !c.segs.is_empty())
            .map(|c| ExportPath {
                segs: c.segs.iter().map(|s| seg_path(*s, entity)).collect(),
                closed: false,
                paint: None,
            })
            .collect(),
    )
}

/// Every stroke of `path` (its own and the extras, #429) as paths for a
/// machine: each stroke's centreline at its offset, dashes split. An own
/// stroke with a width profile follows its outline instead, as it does
/// without extras (#526: the profile must not be lost beside them).
fn styled_strokes(path: &ExportPath, st: &Style) -> Option<Vec<ExportPath>> {
    let entity = path.segs.first()?.entity;
    let strokes = locus_stroke::layer_strokes(
        &path_chain(path),
        st.width,
        &st.line,
        &locus_stroke::Limits::default(),
    )
    .ok()?;
    let mut out = Vec::new();
    for ls in strokes {
        for c in ls.chains {
            let p = ExportPath {
                segs: c.segs.iter().map(|s| seg_path(*s, entity)).collect(),
                closed: c.closed,
                paint: None,
            };
            let runs = if ls.line.shaped() {
                own_stroke(&p, ls.width, &ls.line)
            } else {
                dash_runs(&p, &ls.line)
            };
            match runs {
                Some(ds) => out.extend(ds),
                None => out.push(p),
            }
        }
    }
    Some(out)
}

/// An export path as the pieces a stroke follows: lines and arcs in travel
/// order (Béziers as biarcs within [`EXPORT_TOL`]).
#[must_use]
pub fn path_chain(p: &ExportPath) -> locus_stroke::Chain {
    chain_with(p, &Pieces::default())
}

fn chain_with(p: &ExportPath, pieces: &Pieces) -> locus_stroke::Chain {
    use locus_region::Seg;
    let arc = |a: &Arc| Seg::Arc {
        center: a.center,
        radius: a.radius(),
        start: a.start_angle(),
        sweep: a.sweep(),
    };
    let mut segs = Vec::new();
    for s in &p.segs {
        let mut part: Vec<Seg> = match s.shape {
            Shape::Line(l) => vec![Seg::Line { a: l.a, b: l.b }],
            Shape::Arc(a) => vec![arc(&a)],
            Shape::Circle(c) => vec![Seg::Arc {
                center: c.center,
                radius: c.radius,
                start: 0.0,
                sweep: core::f64::consts::TAU,
            }],
            // Biarc pieces are stored CCW: orient each along the curve.
            Shape::Cubic(c) => pieces
                .oriented(&c)
                .into_iter()
                .map(|(pc, back)| match pc {
                    Piece::Line(l) => Seg::Line { a: l.a, b: l.b },
                    Piece::Arc(a) => {
                        if back {
                            arc(&a).reversed()
                        } else {
                            arc(&a)
                        }
                    }
                })
                .collect(),
        };
        if s.reversed {
            part.reverse();
            for q in &mut part {
                *q = q.reversed();
            }
        }
        segs.extend(part);
    }
    locus_stroke::Chain {
        segs,
        closed: p.closed,
    }
}

/// The outline of `path` stroked at `width` with `line`, as closed export
/// paths; `None` when it can't be built.
#[must_use]
pub fn outline_paths(path: &ExportPath, width: f64, line: &LineStyle) -> Option<Vec<ExportPath>> {
    let entity = path.segs.first()?.entity;
    let area = locus_stroke::expand(
        &path_chain(path),
        width,
        line,
        &locus_stroke::Limits::default(),
    )
    .ok()?;
    Some(
        area.loops
            .iter()
            .filter_map(loop_path)
            .map(|mut p| {
                // Keep the source entity, so validation and selection export
                // still know where each piece came from.
                for s in &mut p.segs {
                    s.entity = entity;
                }
                halved_circles(p)
            })
            .collect(),
    )
}

/// An outline loop that is a whole circle, as two half arcs (#692). Writers
/// draw a lone circle one fixed way round on the page, whatever its direction
/// and however the page is flipped (tiny-skia's `push_circle`, SVG's arc pair,
/// PDF's quarter arcs): a ring's rim and hole could then wind alike, and its
/// non-zero fill would be a disc. Every writer follows an arc's direction.
fn halved_circles(mut p: ExportPath) -> ExportPath {
    if let [seg] = p.segs.as_slice()
        && let Shape::Circle(c) = seg.shape
    {
        let at = |t: f64| c.center + Vec2::from_angle(t) * c.radius;
        let (e, w) = (at(0.0), at(core::f64::consts::PI));
        let reversed = seg.reversed;
        let half = |start, end| PathSeg {
            entity: seg.entity,
            shape: Shape::Arc(Arc {
                center: c.center,
                start,
                end,
            }),
            reversed,
        };
        // From the east point: anticlockwise the upper half then the lower;
        // backwards, the lower then the upper.
        p.segs = if reversed {
            vec![half(w, e), half(e, w)]
        } else {
            vec![half(e, w), half(w, e)]
        };
    }
    p
}

/// The outline of `path` stroked at `width` with `line` for drawing (#426):
/// variable-width spans keep their fitted cubics within `EXPORT_TOL` (ADR
/// 0019 option (b)). `None` when it can't be built.
#[must_use]
pub fn outline_curves(path: &ExportPath, width: f64, line: &LineStyle) -> Option<Vec<ExportPath>> {
    let entity = path.segs.first()?.entity;
    let o = locus_stroke::outline(
        &path_chain(path),
        width,
        line,
        locus_geom::EXPORT_TOL,
        &locus_stroke::Limits::default(),
    )
    .ok()?;
    Some(
        o.loops
            .iter()
            .filter(|l| !l.is_empty())
            .map(|l| {
                halved_circles(ExportPath {
                    segs: l
                        .iter()
                        .map(|piece| match *piece {
                            locus_stroke::OutPiece::Seg(seg) => seg_path(seg, entity),
                            locus_stroke::OutPiece::Cubic(c) => PathSeg {
                                entity,
                                shape: Shape::Cubic(c),
                                reversed: false,
                            },
                        })
                        .collect(),
                    closed: true,
                    paint: None,
                })
            })
            .collect(),
    )
}

/// `shape` moved by `d`.
fn translated(shape: Shape, d: Vec2) -> Shape {
    match shape {
        Shape::Line(l) => Shape::Line(Line::new(l.a + d, l.b + d)),
        Shape::Arc(a) => Shape::Arc(Arc {
            center: a.center + d,
            start: a.start + d,
            end: a.end + d,
        }),
        Shape::Circle(c) => Shape::Circle(Circle {
            center: c.center + d,
            radius: c.radius,
        }),
        Shape::Cubic(c) => Shape::Cubic(Cubic {
            p0: c.p0 + d,
            c0: c.c0 + d,
            c1: c.c1 + d,
            p1: c.p1 + d,
        }),
    }
}

/// One region piece as an export segment: a clockwise arc is the
/// counter-clockwise arc travelled backwards.
/// `c`'s pieces as a path of `entity`, drawn in `paint`.
pub(crate) fn chain_path(
    c: &locus_stroke::Chain,
    entity: EntityId,
    paint: Paint,
) -> Option<ExportPath> {
    (!c.segs.is_empty()).then(|| ExportPath {
        segs: c.segs.iter().map(|s| seg_path(*s, entity)).collect(),
        closed: c.closed,
        paint: Some(paint),
    })
}

fn seg_path(seg: locus_region::Seg, entity: EntityId) -> PathSeg {
    let (shape, reversed) = match seg {
        locus_region::Seg::Line { a, b } => (Shape::Line(Line::new(a, b)), false),
        locus_region::Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => {
            let at = |t: f64| center + Vec2::from_angle(t) * radius;
            if sweep.abs() >= core::f64::consts::TAU - 1e-9 {
                // A whole circle keeps its direction: an outline's hole
                // runs the other way, and is filled non-zero (#692).
                (Shape::Circle(Circle { center, radius }), sweep < 0.0)
            } else if sweep >= 0.0 {
                (
                    Shape::Arc(Arc {
                        center,
                        start: at(start),
                        end: at(start + sweep),
                    }),
                    false,
                )
            } else {
                (
                    Shape::Arc(Arc {
                        center,
                        start: at(start + sweep),
                        end: at(start),
                    }),
                    true,
                )
            }
        }
    };
    PathSeg {
        entity,
        shape,
        reversed,
    }
}

/// A loop of boolean `id`'s result (#602) as export writes it, and the
/// canvas strokes it: the whole loop, except along a curve that is drawn by
/// itself (a letter that stays, or a shape drawn later that makes a hole),
/// so a plotter doesn't trace it twice; the rest are then open runs. With
/// Keep sources both are drawn on purpose.
#[must_use]
pub fn result_paths(
    doc: &Document,
    replaced: &locus_doc::boolean::Replaced,
    id: locus_doc::BooleanId,
    l: &locus_region::Loop,
) -> Vec<ExportPath> {
    let l = &replaced.split_at_unpicked(id, l);
    let Some(whole) = loop_path(l) else {
        return Vec::new();
    };
    let keep = doc
        .boolean(id)
        .and_then(|b| b.result.as_ref())
        .is_some_and(|r| r.keep_sources);
    // Drawn by itself already: a letter that stays, or a curve drawn later
    // (a hole made by a circle), which is cut in full.
    let drawn = |s: &PathSeg| {
        !keep
            && !replaced.is_unpicked_line(id, s.entity)
            && !replaced.curves.contains(&s.entity)
            && !replaced.kept.contains_key(&s.entity)
            && (doc.text(s.entity).is_some() || !replaced.sources.contains(&s.entity))
            && doc
                .entity(s.entity)
                .is_some_and(|e| !e.construction && !e.style.stroke_off)
    };
    // A shape that wasn't picked draws itself (#870).
    let drawn: Vec<bool> = whole
        .segs
        .iter()
        .zip(&l.edges)
        .map(|(s, e)| drawn(s) || !keep && replaced.along_unpicked(doc, id, &e.seg))
        .collect();
    let Some(first) = drawn.iter().position(|d| *d) else {
        return vec![whole];
    };
    // Walk once round from just after a drawn edge, so no run wraps past
    // the loop's end; the walk ends on that edge, which closes the last run.
    let n = whole.segs.len();
    let mut out = Vec::new();
    let mut run = Vec::new();
    for i in 1..=n {
        let s = whole.segs[(first + i) % n];
        if !drawn[(first + i) % n] {
            run.push(s);
        } else if !run.is_empty() {
            out.push(ExportPath {
                segs: std::mem::take(&mut run),
                closed: false,
                paint: Default::default(),
            });
        }
    }
    out
}

/// A region loop as a closed export path (#451). Region arcs carry a signed
/// sweep; a clockwise one is the counter-clockwise arc travelled backwards.
pub(crate) fn loop_path(l: &locus_region::Loop) -> Option<ExportPath> {
    let segs: Vec<PathSeg> = l
        .edges
        .iter()
        .map(|e| {
            let entity = EntityId::new(e.source);
            let (shape, reversed) = match e.seg {
                locus_region::Seg::Line { a, b } => (Shape::Line(Line::new(a, b)), false),
                locus_region::Seg::Arc {
                    center,
                    radius,
                    start,
                    sweep,
                } => {
                    let at = |t: f64| center + Vec2::from_angle(t) * radius;
                    if sweep.abs() >= core::f64::consts::TAU - 1e-9 {
                        (Shape::Circle(Circle { center, radius }), sweep < 0.0)
                    } else if sweep >= 0.0 {
                        (
                            Shape::Arc(Arc {
                                center,
                                start: at(start),
                                end: at(start + sweep),
                            }),
                            false,
                        )
                    } else {
                        (
                            Shape::Arc(Arc {
                                center,
                                start: at(start + sweep),
                                end: at(start),
                            }),
                            true,
                        )
                    }
                }
            };
            PathSeg {
                entity,
                shape,
                reversed,
            }
        })
        .collect();
    (!segs.is_empty()).then_some(ExportPath {
        segs,
        closed: true,
        paint: Default::default(),
    })
}

/// A sentence about fills a file won't have, for one layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOutNote {
    pub layer: LayerId,
    /// About halftones, rather than colours.
    pub halftone: bool,
    /// The outlines of the areas concerned.
    pub entities: Vec<EntityId>,
    pub message: String,
}

/// One region's halftone dots, for a layer that draws or engraves them.
#[derive(Debug, Clone, PartialEq)]
pub struct DotFill {
    /// The region's outline.
    pub entities: Vec<EntityId>,
    /// The fill's colour.
    pub colour: [u8; 3],
    /// Grid rows of dots. A line pattern's row is its strips.
    pub rows: Vec<Vec<Dot>>,
    /// A line pattern, so the words say lines.
    pub lines: bool,
}

/// One dot, or one strip of a line pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct Dot {
    /// What is painted: more than one loop when the outline splits it, or
    /// a region's hole lies inside it.
    pub loops: Vec<locus_region::Loop>,
    /// A strip's middle and its width along it, before the outline cuts it.
    pub spine: Vec<(Vec2, f64)>,
}

/// What became of one region's dots on a layer that draws or engraves them.
#[derive(Debug, Clone, PartialEq)]
pub struct DotNote {
    /// The region's outline.
    pub entities: Vec<EntityId>,
    /// Drawn with a pen, else engraved.
    pub pen: bool,
    /// A line pattern: the counts are of lines.
    pub lines: bool,
    /// Dots (or strips) marked.
    pub dots: usize,
    /// No wider than the pen: one touch.
    pub touched: usize,
    /// No hatch line crosses them: one line through the middle.
    pub single: usize,
    /// Too many lines to fill: outlines only (a pen), or left out (engrave).
    pub over: bool,
}

/// What became of one region's dots on a layer that cuts them as holes.
#[derive(Debug, Clone, PartialEq)]
pub struct HoleNote {
    /// The region's outline.
    pub entities: Vec<EntityId>,
    /// A line pattern: the counts are of slots.
    pub slots: bool,
    /// Holes in the file.
    pub cut: usize,
    /// Dots left out as too small to cut.
    pub small: usize,
    /// Dots left out to keep a solid edge.
    pub edge: usize,
    /// Holes cut smaller than the dot shown.
    pub smaller: usize,
    /// What the fill asks to keep between them, mm.
    pub keep: f64,
}

/// A coloured area whose colour no writer gets (#889).
#[derive(Clone, Debug, PartialEq)]
pub struct LostFill {
    pub layer: LayerId,
    /// The entities its outline is drawn from.
    pub entities: Vec<EntityId>,
    /// The fill is a halftone (#1043).
    pub halftone: bool,
}

/// What [`collect_fills`] finds it can't write.
struct Unwritten<'a> {
    too_dense: &'a mut Vec<(LayerId, Vec<EntityId>, crate::gradient_hatch::TooDense)>,
    lost: &'a mut Vec<LostFill>,
    too_many_dots: &'a mut Vec<(LayerId, Vec<EntityId>, crate::halftone::Refused)>,
}

/// Does a layer of this operation engrave a gradient's hatch lines (#436)?
/// An Engrave layer that isn't outline only.
#[must_use]
pub fn engraves_hatch(op: &Operation) -> bool {
    matches!(op, Operation::Engrave(p)
        if p.mode != locus_doc::EngraveMode::Line && p.hatch_spacing > 0.0)
}

/// The document's region fills (#451) on exported Draw layers. Machine
/// layers write no fills: their software reads every path as a cut, and
/// fills stay visual (SPEC §7). Regions are per layer and resolved by the
/// same function as the canvas, with the stored colour and opacity (#457).
///
/// A gradient that asks for hatch on machines (#436) also gets its lines: on
/// the fill of a Draw layer, or as an area of an Engrave layer.
fn collect_fills(
    doc: &Document,
    layers: &mut [ExportLayer],
    drawn: Option<&Drawn<'_>>,
    built: Option<&[locus_region::Region]>,
    replaced: &locus_doc::boolean::Replaced,
    unwritten: &mut Unwritten<'_>,
    searched: &OnceCell<Vec<locus_region::Region>>,
) -> Vec<ExportFill> {
    let engraved = |l: &ExportLayer| {
        matches!(l.operation, Operation::Engrave(_))
            && doc
                .layer(l.id)
                .is_some_and(|d| !d.regions.knockout_by.is_empty())
    };
    if doc.region_fills().is_empty() && !layers.iter().any(engraved) {
        return Vec::new();
    }
    let regions: &[locus_region::Region] = match (built, drawn) {
        (Some(rs), _) => rs,
        (None, Some(d)) => d.regions,
        (None, None) => searched.get_or_init(|| locus_doc::regions::regions(doc)),
    };
    // Engrave layers' own fill leaves out what knocks it out (#459); a
    // boolean's sources knock out nothing, its result does (#602).
    let covering = locus_doc::holes::covering(doc, regions);
    for l in layers.iter_mut().filter(|l| engraved(l)) {
        l.knockouts = locus_doc::layer_links::knockouts(doc, l.id, regions)
            .into_iter()
            .filter(|r| !replaced.regions.contains(&r.key))
            .map(|r| {
                let at = regions.binary_search_by(|o| o.key.cmp(&r.key)).ok();
                match at.and_then(|i| covering.get(&i)) {
                    Some(all) => all.loops.clone(),
                    None => crate::gradient_hatch::area_of(r).loops,
                }
            })
            .collect();
    }
    let mut fills = match drawn {
        Some(d) => d.fills.to_vec(),
        None => locus_doc::region_fill::resolve(doc, regions),
    };
    let knocked = match drawn {
        Some(d) => d.knocked.to_vec(),
        None => {
            let cut = locus_doc::text_regions::cut_out(doc, regions);
            locus_doc::layer_links::knocked_out(doc, regions, &fills, &cut)
        }
    };
    let mut dots = halftone_paths(
        doc,
        regions,
        &fills,
        &knocked,
        replaced,
        unwritten.too_many_dots,
    );
    // As the canvas paints them: by layer, and letters over the shapes they
    // lie on (#538).
    locus_doc::regions::paint_order(doc, regions)
        .into_iter()
        .filter_map(|i| {
            // A boolean's sources aren't painted (#602).
            if replaced.regions.contains(&regions[i].key) {
                return None;
            }
            // A piece is painted once, whole (#870).
            let (r, left) = replaced.pieces.painted(regions, i, &knocked)?;
            let fill = fills[i].take()?;
            let colour = fill.painted()?;
            let layer = locus_doc::regions::layer_of(doc, r)?;
            let l = layers.iter_mut().find(|l| l.id == layer)?;
            // What knockouts leave of it (#459); its frame stays the whole
            // region's.
            let area = left.unwrap_or_else(|| crate::gradient_hatch::area_of(r));
            let hatch = fill
                .gradient
                .as_deref()
                .filter(|g| {
                    matches!(
                        g.machine,
                        locus_doc::gradient::GradientMachine::Hatch { .. }
                    )
                })
                .and_then(|g| {
                    let f = locus_doc::gradient::region_frame(r, g)?;
                    let h = crate::gradient_hatch::hatch(area.clone(), g, &f, fill.opacity);
                    if let Err(e) = h {
                        let mut ents: Vec<EntityId> = r
                            .outer
                            .edges
                            .iter()
                            .map(|e| EntityId::new(e.source))
                            .collect();
                        ents.dedup();
                        unwritten.too_dense.push((layer, ents, e));
                    }
                    // Too dense: no lines, and an Engrave layer leaves the
                    // region out, as reported (#620).
                    Some(h.unwrap_or_default())
                });
            let mut paths: Vec<ExportPath> = area.loops.iter().filter_map(loop_path).collect();
            // A result's fill goes with the result (#602), as its paths do.
            if let Some(id) = locus_doc::boolean::result_of(doc, &r.key) {
                for s in paths.iter_mut().flat_map(|p| &mut p.segs) {
                    s.entity = EntityId::new(id.get());
                }
            }
            let halftone = fill.halftone.is_some();
            let lose = |unwritten: &mut Unwritten<'_>, paths: &[ExportPath]| {
                if !paths.is_empty() {
                    unwritten.lost.push(LostFill {
                        layer,
                        entities: paths.iter().flat_map(ExportPath::entities).collect(),
                        halftone,
                    });
                }
            };
            if matches!(l.operation, Operation::Engrave(_)) {
                // Only the dots are engraved, not the area (#1043). A
                // refused halftone, reported already, engraves nothing.
                if halftone {
                    if engraves_hatch(&l.operation) {
                        if let Some(d) = dots.remove(&i) {
                            l.dot_fills.push(dot_fill(&d, &paths, colour));
                        }
                        l.gradient_areas.push(crate::gradient_hatch::GradientArea {
                            loops: area.loops,
                            hatch: Vec::new(),
                        });
                    } else {
                        lose(unwritten, &paths);
                    }
                    return None;
                }
                let engraved =
                    engraves_hatch(&l.operation) && hatch.as_ref().is_some_and(|h| !h.is_empty());
                if let Some(hatch) = hatch {
                    l.gradient_areas.push(crate::gradient_hatch::GradientArea {
                        loops: area.loops,
                        hatch,
                    });
                }
                // An engraved gradient is in the file, as its lines.
                if !engraved {
                    lose(unwritten, &paths);
                }
                return None;
            }
            if !l.uses_object_style() {
                let cuts = fill.halftone.as_deref().is_some_and(|h| {
                    h.cut_holes && crate::halftone::hole_rule(&l.operation, h.keep).is_some()
                });
                if !cuts {
                    lose(unwritten, &paths);
                } else if dots.contains_key(&i) {
                    // (Over a limit otherwise, which is already noted.)
                    let entities = paths.iter().flat_map(ExportPath::entities).collect();
                    cut_holes(l, r, &fill, &area, entities, unwritten);
                }
                return None;
            }
            if paths.is_empty() {
                return None; // all knocked out
            }
            let gradient = fill
                .gradient
                .as_deref()
                .and_then(|g| locus_doc::gradient::region_frame(r, g).map(|f| (g.clone(), f)));
            // For a pen plotter, which draws them.
            if matches!(l.operation, Operation::Draw)
                && let Some(d) = dots.get(&i)
            {
                l.dot_fills.push(dot_fill(d, &paths, colour));
            }
            Some(ExportFill {
                layer,
                paths,
                colour,
                opacity: fill.opacity.clamp(0.0, 1.0),
                gradient,
                hatch: hatch.unwrap_or_default(),
                halftone: fill.halftone.is_some().then(|| {
                    let d = dots.remove(&i).unwrap_or_default();
                    d.loops.iter().filter_map(loop_path).collect()
                }),
            })
        })
        .collect()
}

/// A region's dots, row by row.
pub(crate) fn dot_fill(
    dots: &crate::halftone::Dots,
    outline: &[ExportPath],
    colour: [u8; 3],
) -> DotFill {
    let dot = |k: usize| {
        let from = k.checked_sub(1).and_then(|k| dots.ends.get(k));
        Dot {
            loops: dots.loops[from.copied().unwrap_or(0)..dots.ends[k]].to_vec(),
            spine: dots.spines.get(k).cloned().unwrap_or_default(),
        }
    };
    let mut from = 0;
    let rows = dots
        .rows
        .iter()
        .map(|&to| {
            let row = (from..to).map(dot).collect::<Vec<_>>();
            from = to;
            row
        })
        .filter(|row| !row.is_empty())
        .collect();
    DotFill {
        entities: outline.iter().flat_map(ExportPath::entities).collect(),
        colour,
        rows,
        lines: !dots.spines.is_empty(),
    }
}

/// Cut a region's halftone out of a Cut or Drag knife layer as holes.
fn cut_holes(
    layer: &mut ExportLayer,
    r: &locus_region::Region,
    fill: &locus_doc::region_fill::RegionFill,
    area: &locus_region::Area,
    entities: Vec<EntityId>,
    unwritten: &mut Unwritten<'_>,
) {
    let Some(h) = fill.halftone.as_deref() else {
        return;
    };
    let (Some(rule), Some(&entity)) = (
        crate::halftone::hole_rule(&layer.operation, h.keep),
        entities.first(),
    ) else {
        return;
    };
    let Some(frame) = locus_doc::gradient::region_frame_at(r, h.frame_angle, h.frame_flip) else {
        return;
    };
    match crate::halftone::holes(area, h, &frame, rule) {
        Ok(made) => {
            layer.hole_notes.push(HoleNote {
                slots: h.pattern == locus_doc::halftone::DotPattern::Line,
                cut: made.loops.len(),
                small: made.small,
                edge: made.edge,
                smaller: made.smaller,
                keep: h.keep,
                entities,
            });
            layer.holes.push(
                made.loops
                    .iter()
                    .filter_map(|l| hole_path(l, entity))
                    .collect(),
            );
        }
        Err(refused) => unwritten.too_many_dots.push((layer.id, entities, refused)),
    }
}

/// Start a closed path at its corner nearest `pen`.
fn start_near(path: &mut ExportPath, pen: Vec2) {
    if !path.closed || path.segs.len() < 2 {
        return;
    }
    let nearest = path
        .segs
        .iter()
        .enumerate()
        .min_by(|a, b| {
            pen.distance(a.1.start())
                .total_cmp(&pen.distance(b.1.start()))
        })
        .map_or(0, |(k, _)| k);
    path.segs.rotate_left(nearest);
}

/// One hole as a path of `entity`: a circle as a circle.
fn hole_path(l: &locus_region::Loop, entity: EntityId) -> Option<ExportPath> {
    let circle = match l.edges.as_slice() {
        [a, b] => match (a.seg, b.seg) {
            (
                locus_region::Seg::Arc {
                    center,
                    radius,
                    sweep,
                    ..
                },
                locus_region::Seg::Arc {
                    center: other,
                    sweep: rest,
                    ..
                },
            ) if center == other && (sweep + rest - core::f64::consts::TAU).abs() < 1e-9 => {
                Some(Circle { center, radius })
            }
            _ => None,
        },
        _ => None,
    };
    match circle {
        Some(c) => Some(ExportPath {
            segs: vec![PathSeg {
                entity,
                shape: Shape::Circle(c),
                reversed: false,
            }],
            closed: true,
            paint: Default::default(),
        }),
        None => {
            let mut path = loop_path(l)?;
            for s in &mut path.segs {
                s.entity = entity;
            }
            Some(path)
        }
    }
}

/// The dots of every halftone as paths, by region. Those over a limit get
/// none, and are noted, in document order (#1043).
fn halftone_paths(
    doc: &Document,
    regions: &[locus_region::Region],
    fills: &[Option<locus_doc::region_fill::RegionFill>],
    knocked: &[Option<locus_region::Area>],
    replaced: &locus_doc::boolean::Replaced,
    over: &mut Vec<(LayerId, Vec<EntityId>, crate::halftone::Refused)>,
) -> BTreeMap<usize, crate::halftone::Dots> {
    let areas = crate::halftone::painted(doc, regions, fills, knocked, replaced);
    let made: Vec<_> = areas
        .iter()
        .map(|a| crate::halftone::dots(&a.area, a.halftone, &a.frame))
        .collect();
    let counts: Vec<_> = made
        .iter()
        .zip(&areas)
        .map(|(m, a)| (m.as_ref().ok().map(|d| d.count), a.halftone.spacing))
        .collect();
    let limit = crate::halftone::file_limit(&counts);
    areas
        .iter()
        .zip(made)
        .zip(limit)
        .filter_map(|((a, made), refused)| {
            let refused = match made {
                Ok(d) if refused.is_none() => {
                    return Some((a.region, d));
                }
                Ok(_) => refused.map(crate::halftone::Refused::TooMany),
                Err(e) => Some(e),
            };
            let r = &regions[a.region];
            let layer = locus_doc::regions::layer_of(doc, r)?;
            let mut ents: Vec<EntityId> = r
                .outer
                .edges
                .iter()
                .map(|e| EntityId::new(e.source))
                .collect();
            ents.dedup();
            over.push((layer, ents, refused?));
            None
        })
        .collect()
}

/// One cached text contour as an export path (SPEC §9). Zero-length or
/// non-finite segments are dropped, so an exporter never sees a degenerate one.
fn text_path(entity: EntityId, c: &locus_text::Contour) -> Option<ExportPath> {
    let mut from = c.start;
    let mut segs = Vec::with_capacity(c.segs.len());
    for s in &c.segs {
        let shape = match *s {
            locus_text::Seg::Line { end } => Shape::Line(Line::new(from, end)),
            locus_text::Seg::Cubic { c0, c1, end } => Shape::Cubic(Cubic::new(from, c0, c1, end)),
        };
        from = s.end();
        let b = shape.bbox();
        if shape.is_degenerate() || !b.min.is_finite() || !b.max.is_finite() {
            continue;
        }
        segs.push(PathSeg {
            entity,
            shape,
            reversed: false,
        });
    }
    (!segs.is_empty()).then_some(ExportPath {
        segs,
        closed: c.closed,
        paint: Default::default(),
    })
}

fn near(a: Vec2, b: Vec2) -> bool {
    a.distance(b) <= EXPORT_TOL
}

/// Join segments end to end where endpoints lie within [`EXPORT_TOL`].
///
/// Greedy and deterministic: paths start from the lowest-index unused segment
/// and grow at the tail then the head, always taking the nearest match
/// (ties by input order). Where three or more segments meet at one point the
/// chain simply continues with the nearest and leaves the rest as further paths.
#[must_use]
pub fn chain(segs: Vec<PathSeg>) -> Vec<ExportPath> {
    let ends = Ends::new(&segs);
    let mut used = vec![false; segs.len()];
    let mut out = Vec::new();
    for i in 0..segs.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        if matches!(segs[i].shape, Shape::Circle(_)) {
            out.push(ExportPath {
                segs: vec![segs[i]],
                closed: true,
                paint: Default::default(),
            });
            continue;
        }
        let mut path: VecDeque<PathSeg> = VecDeque::from([segs[i]]);
        let closed = loop {
            if path.len() >= 2 && near(path[path.len() - 1].end(), path[0].start()) {
                break true;
            }
            let tail = path[path.len() - 1].end();
            let Some((j, flip)) = ends.nearest_join(&used, tail) else {
                break false;
            };
            used[j] = true;
            path.push_back(if flip { segs[j].flipped() } else { segs[j] });
        };
        if !closed {
            // Grow the head too; a chain may have been started mid-way.
            loop {
                let head = path[0].start();
                let Some((j, flip)) = ends.nearest_join(&used, head) else {
                    break;
                };
                used[j] = true;
                // Joining at our head: the new segment must END at `head`.
                path.push_front(if flip { segs[j] } else { segs[j].flipped() });
                if path.len() >= 2 && near(path[path.len() - 1].end(), path[0].start()) {
                    break;
                }
            }
        }
        let closed = path.len() >= 2 && near(path[path.len() - 1].end(), path[0].start());
        out.push(ExportPath {
            segs: path.into(),
            closed,
            paint: Default::default(),
        });
    }
    out
}

/// One end of a segment: the segment, whether it is its end rather than its
/// start, and where it is.
type End = (usize, bool, Vec2);

/// Every segment end by the cell it is in, so a join looks only at the ends
/// nearby: searching them all took 2 s on a 74k-entity trace (#837).
struct Ends(HashMap<(i64, i64), Vec<End>>);

/// The cell of `p`. Cells are [`EXPORT_TOL`] wide, so every end within that
/// of `p` is in `p`'s cell or one next to it.
#[allow(clippy::cast_possible_truncation)]
fn cell(p: Vec2) -> (i64, i64) {
    let at = |v: f64| (v / EXPORT_TOL).floor() as i64;
    (at(p.x), at(p.y))
}

impl Ends {
    fn new(segs: &[PathSeg]) -> Self {
        let mut cells: HashMap<_, Vec<End>> = HashMap::new();
        for (j, s) in segs.iter().enumerate() {
            let Some((a, b)) = s.shape.ends() else {
                continue;
            };
            for (end, flip) in [(a, false), (b, true)] {
                cells.entry(cell(end)).or_default().push((j, flip, end));
            }
        }
        Self(cells)
    }

    /// Nearest unused non-circle segment with an endpoint at `p`, ties by
    /// input order, its start before its end.
    /// `flip` = the segment must be reversed to *start* at `p`.
    fn nearest_join(&self, used: &[bool], p: Vec2) -> Option<(usize, bool)> {
        let (x, y) = cell(p);
        let mut best: Option<(f64, usize, bool)> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                let at = (x.saturating_add(dx), y.saturating_add(dy));
                for &(j, flip, end) in self.0.get(&at).into_iter().flatten() {
                    let d = end.distance(p);
                    if !used[j] && d <= EXPORT_TOL && best.is_none_or(|b| (d, j, flip) < b) {
                        best = Some((d, j, flip));
                    }
                }
            }
        }
        best.map(|(_, j, flip)| (j, flip))
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    pub fn seg(id: u64, a: (f64, f64), b: (f64, f64)) -> PathSeg {
        PathSeg {
            entity: EntityId::new(id),
            shape: Shape::Line(Line::new(Vec2::new(a.0, a.1), Vec2::new(b.0, b.1))),
            reversed: false,
        }
    }

    pub fn layer(op: locus_doc::OperationKind, segs: Vec<PathSeg>) -> ExportLayer {
        let mut l = ExportLayer::new(
            LayerId::new(1),
            "L".into(),
            [0, 0, 0],
            op.default_operation(),
        );
        l.paths = chain(segs);
        l
    }

    /// Axis-aligned rectangle as four lines with ids `base..base+4`.
    pub fn rect(base: u64, x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<PathSeg> {
        vec![
            seg(base, (x0, y0), (x1, y0)),
            seg(base + 1, (x1, y0), (x1, y1)),
            seg(base + 2, (x1, y1), (x0, y1)),
            seg(base + 3, (x0, y1), (x0, y0)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    /// #837: the ends near a point give the same joins as searching them
    /// all, ties and ends either side of a cell's edge included.
    #[test]
    fn the_nearby_ends_give_what_searching_them_all_gave() {
        fn all(segs: &[PathSeg], used: &[bool], p: Vec2) -> Option<(usize, bool)> {
            let mut best: Option<(usize, bool, f64)> = None;
            for (j, s) in segs.iter().enumerate() {
                if used[j] {
                    continue;
                }
                let Some((a, b)) = s.shape.ends() else {
                    continue;
                };
                for (d, flip) in [(a.distance(p), false), (b.distance(p), true)] {
                    if d <= EXPORT_TOL && best.is_none_or(|(_, _, bd)| d < bd) {
                        best = Some((j, flip, d));
                    }
                }
            }
            best.map(|(j, f, _)| (j, f))
        }
        // Ends a fraction of the tolerance apart, on both sides of zero, many
        // shared, a few not numbers.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut at = move || {
            #[allow(clippy::cast_precision_loss)]
            let step = |k: u64| (k as f64 - 6.0) * EXPORT_TOL * 0.45;
            if next(200) == 0 {
                (f64::NAN, step(next(12)))
            } else {
                (step(next(12)), step(next(12)))
            }
        };
        let segs: Vec<PathSeg> = (0..600).map(|i| seg(i, at(), at())).collect();
        let ends = Ends::new(&segs);
        let used: Vec<bool> = (0..segs.len()).map(|i| i % 3 == 0).collect();
        let mut joined = 0;
        for _ in 0..2000 {
            let (x, y) = at();
            let p = Vec2::new(x, y);
            let found = ends.nearest_join(&used, p);
            assert_eq!(found, all(&segs, &used, p), "{p:?}");
            joined += usize::from(found.is_some());
        }
        assert!(joined > 500, "{joined} joins");
    }

    /// #692: a closed circle's stroke outline is a ring, its hole running
    /// the other way, so filling it non-zero (the PNG writer's inside and
    /// outside strokes, the GPU scene's every stroke) leaves the middle
    /// empty. A whole-circle piece used to lose its direction.
    #[test]
    fn a_circles_stroke_outline_is_a_ring() {
        use locus_stroke::Align;
        let circle = ExportPath {
            segs: vec![PathSeg {
                entity: EntityId::new(1),
                shape: Shape::Circle(Circle {
                    center: Vec2::new(5.0, 5.0),
                    radius: 10.0,
                }),
                reversed: false,
            }],
            closed: true,
            paint: None,
        };
        let signed_area = |paths: &[ExportPath]| {
            let mut area = 0.0;
            for p in paths {
                let mut pts = Vec::new();
                for seg in path_chain(p).segs {
                    seg.flatten_into(1e-4, &mut pts);
                }
                for w in pts.windows(2) {
                    area += w[0].x * w[1].y - w[1].x * w[0].y;
                }
                if let (Some(a), Some(b)) = (pts.last(), pts.first()) {
                    area += a.x * b.y - b.x * a.y;
                }
            }
            (area / 2.0).abs()
        };
        let ring = |r0: f64, r1: f64| core::f64::consts::PI * (r1 * r1 - r0 * r0);
        let centred = outline_curves(&circle, 2.0, &LineStyle::default()).unwrap_or_default();
        let a = signed_area(&centred);
        assert!((a - ring(9.0, 11.0)).abs() < 0.5, "centred: {a}");
        for (align, r0, r1) in [(Align::Outside, 10.0, 12.0), (Align::Inside, 8.0, 10.0)] {
            let line = LineStyle {
                align,
                ..LineStyle::default()
            };
            let loops = outline_paths(&circle, 2.0, &line).unwrap_or_default();
            assert!(
                loops
                    .iter()
                    .flat_map(|l| &l.segs)
                    .all(|s| !matches!(s.shape, Shape::Circle(_))),
                "whole circles are written as arcs, whose direction writers follow"
            );
            let a = signed_area(&loops);
            assert!((a - ring(r0, r1)).abs() < 0.5, "{align:?}: {a}");
        }
    }

    #[test]
    fn out_of_order_and_reversed_segments_form_one_closed_path() {
        let segs = vec![
            seg(1, (0.0, 0.0), (10.0, 0.0)),
            seg(3, (10.0, 10.0), (0.0, 10.0)),
            seg(2, (10.0, 10.0), (10.0, 0.0)), // reversed
            seg(4, (0.0, 0.0), (0.0, 10.0)),   // reversed
        ];
        let paths = chain(segs);
        assert_eq!(paths.len(), 1);
        assert!(paths[0].closed);
        assert_eq!(paths[0].segs.len(), 4);
        for w in paths[0].segs.windows(2) {
            assert!(near(w[0].end(), w[1].start()));
        }
    }

    #[test]
    fn near_coincident_endpoints_join_but_gaps_do_not() {
        let joined = chain(vec![
            seg(1, (0.0, 0.0), (10.0, 0.0)),
            seg(2, (10.0 + 0.0005, 0.0), (10.0, 10.0)),
        ]);
        assert_eq!(joined.len(), 1);
        let gap = chain(vec![
            seg(1, (0.0, 0.0), (10.0, 0.0)),
            seg(2, (10.01, 0.0), (10.0, 10.0)),
        ]);
        assert_eq!(gap.len(), 2);
        assert!(gap.iter().all(|p| !p.closed));
    }

    #[test]
    fn open_chain_started_mid_way_grows_at_the_head() {
        let paths = chain(vec![
            seg(2, (10.0, 0.0), (20.0, 0.0)),
            seg(1, (0.0, 0.0), (10.0, 0.0)),
            seg(3, (20.0, 0.0), (30.0, 0.0)),
        ]);
        assert_eq!(paths.len(), 1);
        assert!(!paths[0].closed);
        assert_eq!(paths[0].start(), Vec2::new(0.0, 0.0));
        assert_eq!(paths[0].end(), Vec2::new(30.0, 0.0));
    }

    #[test]
    fn circle_is_its_own_closed_path() {
        let c = PathSeg {
            entity: EntityId::new(1),
            shape: Shape::Circle(Circle::new(Vec2::new(5.0, 5.0), 2.0)),
            reversed: false,
        };
        let paths = chain(vec![c]);
        assert_eq!(paths.len(), 1);
        assert!(paths[0].closed);
    }

    #[test]
    fn arc_and_line_join() {
        let arc = PathSeg {
            entity: EntityId::new(1),
            shape: Shape::Arc(Arc::new(
                Vec2::new(0.0, 0.0),
                Vec2::new(5.0, 0.0),
                Vec2::new(0.0, 5.0),
            )),
            reversed: false,
        };
        let paths = chain(vec![seg(2, (0.0, 5.0), (0.0, 0.0)), arc]);
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].segs.len(), 2);
    }
}
