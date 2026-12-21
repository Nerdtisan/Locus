// SPDX-License-Identifier: AGPL-3.0-or-later

//! The document's brushes (#430, #435; ADR 0019 decision 1, SPEC §4): a
//! document carries a copy of every brush its objects use, so it opens
//! anywhere. Objects refer to one by [`BrushId`] in their line style, and
//! [`Document::drawn_style`] resolves it for everything that draws, exports
//! or expands.

use crate::command::{Applied, Patch, record};
use crate::document::Document;
use crate::entity::Entity;
use crate::error::DocError;
use crate::ids::{BrushId, EntityId};
use crate::style::Style;
use locus_stroke::{Brush, BrushUse};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Most brushes in one document (ADR 0019, bounded as §6.2.1).
pub const MAX_BRUSHES: usize = 256;

impl Document {
    /// The document's brushes, by id.
    #[must_use]
    pub fn brushes(&self) -> &BTreeMap<BrushId, Brush> {
        &self.brushes
    }

    #[must_use]
    pub fn brush(&self, id: BrushId) -> Option<&Brush> {
        self.brushes.get(&id)
    }

    /// The objects drawn with a brush, in id order.
    #[must_use]
    pub fn brush_users(&self, id: BrushId) -> Vec<EntityId> {
        self.entities
            .iter()
            .filter(|(_, e)| uses(&e.style, id))
            .map(|(i, _)| i)
            .collect()
    }

    /// `e`'s style as it is drawn: its brush resolved from the document. A
    /// brush replaces the dash and the width profile (ADR 0019), so they are
    /// left out while it resolves.
    #[must_use]
    pub fn drawn_style(&self, e: &Entity) -> Style {
        self.resolved(e.style.clone())
    }

    /// [`Document::drawn_style`] of a style that isn't on an object yet.
    #[must_use]
    pub fn resolved(&self, mut style: Style) -> Style {
        if let Some(u) = &mut style.line.brush
            && let Some(b) = self.brushes.get(&BrushId::new(u.brush))
        {
            // Translucent, each copy of the artwork paints every point once
            // (#613): later shapes hide earlier ones, as they do opaque.
            // The one place a line's own settings go over the brush's (#625),
            // so the canvas, export, the CLI and MCP agree.
            let own = u.tweaks.as_deref().and_then(|t| {
                let mut own = b.clone();
                t.apply(&mut own.kind);
                own.validate().ok().map(|()| own)
            });
            let b = own.as_ref().unwrap_or(b);
            u.resolved = Some(if style.opacity < 1.0 {
                occluded(b)
            } else {
                Arc::new(b.clone())
            });
            style.line.dash = None;
            style.line.profile = None;
        }
        style
    }

    /// A style's brush must be in the document.
    pub(crate) fn check_brush_ref(&self, style: &Style) -> Result<(), DocError> {
        match &style.line.brush {
            Some(u) if !self.brushes.contains_key(&BrushId::new(u.brush)) => {
                Err(unknown(BrushId::new(u.brush)))
            }
            _ => Ok(()),
        }
    }
}

fn uses(style: &Style, id: BrushId) -> bool {
    style
        .line
        .brush
        .as_ref()
        .is_some_and(|u| u.brush == id.get())
}

fn unknown(id: BrushId) -> DocError {
    DocError::Invalid(format!("there is no brush {id}"))
}

/// Add `brush`, and draw `apply` with it, as one step.
pub(crate) fn add(
    doc: &mut Document,
    patches: &mut Vec<Patch>,
    out: &mut Applied,
    brush: &Brush,
    apply: &[EntityId],
) -> Result<(), DocError> {
    if doc.brushes.len() >= MAX_BRUSHES {
        return Err(DocError::Invalid(format!(
            "a document has at most {MAX_BRUSHES} brushes"
        )));
    }
    brush.validate()?;
    let id = BrushId::new(doc.alloc_id()?);
    record(
        doc,
        patches,
        Patch::Brush {
            id,
            before: None,
            after: Some(brush.clone()),
        },
    );
    out.brushes.push(id);
    restyle(doc, patches, apply, Some(&BrushUse::new(id.get())))
}

/// Change a brush's definition for every object drawn with it.
pub(crate) fn edit(
    doc: &mut Document,
    patches: &mut Vec<Patch>,
    id: BrushId,
    brush: &Brush,
) -> Result<(), DocError> {
    brush.validate()?;
    let before = doc.brushes.get(&id).cloned().ok_or_else(|| unknown(id))?;
    if before != *brush {
        record(
            doc,
            patches,
            Patch::Brush {
                id,
                before: Some(before),
                after: Some(brush.clone()),
            },
        );
    }
    Ok(())
}

/// Remove a brush. While objects use it this is refused, unless
/// `replace_with_plain`: they then go back to their plain stroke, in the
/// same step.
pub(crate) fn remove(
    doc: &mut Document,
    patches: &mut Vec<Patch>,
    id: BrushId,
    replace_with_plain: bool,
) -> Result<(), DocError> {
    let before = doc.brushes.get(&id).cloned().ok_or_else(|| unknown(id))?;
    let users = doc.brush_users(id);
    if !users.is_empty() && !replace_with_plain {
        return Err(DocError::Invalid(format!(
            "{} objects are drawn with this brush",
            users.len()
        )));
    }
    restyle(doc, patches, &users, None)?;
    record(
        doc,
        patches,
        Patch::Brush {
            id,
            before: Some(before),
            after: None,
        },
    );
    Ok(())
}

/// Set (or clear) the brush of `ids`.
fn restyle(
    doc: &mut Document,
    patches: &mut Vec<Patch>,
    ids: &[EntityId],
    brush: Option<&BrushUse>,
) -> Result<(), DocError> {
    for id in ids {
        let before = doc
            .entity(*id)
            .cloned()
            .ok_or(DocError::UnknownEntity(*id))?;
        // A locked layer keeps its objects as they are, but a removed brush
        // can't stay referenced: that one change is allowed.
        if brush.is_some() {
            doc.check_unlocked(before.layer)?;
        }
        let mut after = before.clone();
        after.style.line.brush = brush.cloned();
        if after != before {
            record(
                doc,
                patches,
                Patch::Entity {
                    id: *id,
                    before: Some(before),
                    after: Some(after),
                },
            );
        }
    }
    Ok(())
}

/// Most brushes whose cut ([`locus_stroke::Brush::occluded`]) is kept.
const OCCLUDED_KEPT: usize = 32;

/// `b` cut for drawing translucent, or `b` itself when nothing overlaps or
/// the cut would pass the piece limit. The cut is kept for the last few
/// brushes, since every translucent object asks for it on each redraw.
fn occluded(b: &Brush) -> Arc<Brush> {
    type Kept = Vec<(Brush, Arc<Brush>)>;
    static KEPT: std::sync::Mutex<Kept> = std::sync::Mutex::new(Vec::new());
    if let Ok(k) = KEPT.lock()
        && let Some((_, c)) = k.iter().find(|(from, _)| from == b)
    {
        return c.clone();
    }
    let cut = Arc::new(b.occluded().unwrap_or_else(|| b.clone()));
    if let Ok(mut k) = KEPT.lock() {
        if k.len() >= OCCLUDED_KEPT {
            k.remove(0);
        }
        k.push((b.clone(), cut.clone()));
    }
    cut
}

#[cfg(test)]
mod tests {
    use crate::command::{Command, Editor};
    use crate::document::Document;
    use crate::entity::Geom;
    use crate::ids::{BrushId, EntityId};
    use crate::style::{Style, StylePatch};
    use locus_geom::Vec2;
    use locus_stroke::{Brush, BrushKind, BrushUse, Variation};

    fn nib(size: f64) -> Brush {
        Brush {
            name: "Nib 30°".to_owned(),
            uid: 0,
            kind: BrushKind::Calligraphic {
                angle: 0.5,
                roundness: 0.2,
                size,
                variation: Variation::Fixed,
            },
        }
    }

    fn line_doc() -> (Editor, EntityId) {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                geom,
                style: Style::default(),
            })
            .unwrap()
            .entities[0]
        };
        let a = add(Geom::Point { pos: Vec2::ZERO });
        let b = add(Geom::Point {
            pos: Vec2::new(10.0, 5.0),
        });
        let l = add(Geom::Line { start: a, end: b });
        (ed, l)
    }

    #[test]
    fn adding_applies_and_undoes_in_one_step() {
        let (mut ed, l) = line_doc();
        let before = ed.document().entities().clone();
        let id = ed
            .apply(&Command::AddBrush {
                brush: nib(2.0),
                apply: vec![l],
            })
            .unwrap()
            .brushes[0];
        let doc = ed.document();
        assert_eq!(doc.brush_users(id), vec![l]);
        let drawn = doc.drawn_style(doc.entity(l).unwrap());
        assert!((drawn.line.nib().unwrap().a - 1.0).abs() < 1e-12);
        assert!(doc.entity(l).unwrap().style.line.nib().is_none());
        ed.undo().unwrap();
        assert!(ed.document().brushes().is_empty());
        assert_eq!(ed.document().entities(), &before);
        ed.redo().unwrap();
        assert_eq!(ed.document().brush_users(id), vec![l]);
    }

    #[test]
    fn editing_reaches_every_use_and_bad_brushes_are_refused() {
        let (mut ed, l) = line_doc();
        let id = ed
            .apply(&Command::AddBrush {
                brush: nib(2.0),
                apply: vec![l],
            })
            .unwrap()
            .brushes[0];
        ed.apply(&Command::EditBrush {
            id,
            brush: nib(6.0),
        })
        .unwrap();
        let doc = ed.document();
        let drawn = doc.drawn_style(doc.entity(l).unwrap());
        assert!((drawn.line.nib().unwrap().a - 3.0).abs() < 1e-12);
        for bad in [nib(f64::NAN), nib(-1.0), nib(1e9)] {
            assert!(
                ed.apply(&Command::EditBrush {
                    id,
                    brush: bad.clone()
                })
                .is_err()
            );
            assert!(
                ed.apply(&Command::AddBrush {
                    brush: bad,
                    apply: Vec::new()
                })
                .is_err()
            );
        }
        // A style can't name a brush the document doesn't have.
        assert!(
            ed.apply(&Command::SetStyle {
                entities: vec![l],
                patch: StylePatch {
                    brush: Some(Some(BrushUse::new(9999))),
                    ..StylePatch::default()
                },
            })
            .is_err()
        );
        assert!(
            ed.apply(&Command::EditBrush {
                id: BrushId::new(9999),
                brush: nib(1.0)
            })
            .is_err()
        );
    }

    #[test]
    fn a_used_brush_is_only_removed_by_going_back_to_plain() {
        let (mut ed, l) = line_doc();
        let id = ed
            .apply(&Command::AddBrush {
                brush: nib(2.0),
                apply: vec![l],
            })
            .unwrap()
            .brushes[0];
        let rm = |replace_with_plain| Command::RemoveBrush {
            id,
            replace_with_plain,
        };
        assert!(ed.apply(&rm(false)).is_err());
        assert_eq!(ed.document().brush_users(id), vec![l]);
        ed.apply(&rm(true)).unwrap();
        assert!(ed.document().brushes().is_empty());
        assert_eq!(ed.document().entity(l).unwrap().style, Style::default());
        ed.undo().unwrap();
        assert_eq!(ed.document().brush_users(id), vec![l], "one step");
    }

    /// #625: a line's own settings draw on that line only, and survive an
    /// edit of the brush.
    #[test]
    fn a_lines_own_settings_go_over_the_brush() {
        let (mut ed, l) = line_doc();
        let id = ed
            .apply(&Command::AddBrush {
                brush: nib(2.0),
                apply: vec![l],
            })
            .unwrap()
            .brushes[0];
        let mut own = BrushUse::new(id.get());
        own.tweaks = Some(Box::new(locus_stroke::BrushTweaks {
            angle: Some(1.25),
            ..Default::default()
        }));
        let set = |brush: BrushUse| Command::SetStyle {
            entities: vec![l],
            patch: StylePatch {
                brush: Some(Some(brush)),
                ..StylePatch::default()
            },
        };
        ed.apply(&set(own.clone())).unwrap();
        let angle = |ed: &Editor| {
            let doc = ed.document();
            let drawn = doc.drawn_style(doc.entity(l).unwrap());
            drawn.line.nib().unwrap().angle
        };
        assert!((angle(&ed) - 1.25).abs() < 1e-12);
        let definition = &ed.document().brush(id).unwrap().kind;
        assert_eq!(definition, &nib(2.0).kind, "the brush is untouched");
        ed.apply(&Command::EditBrush {
            id,
            brush: nib(6.0),
        })
        .unwrap();
        assert!((angle(&ed) - 1.25).abs() < 1e-12);
        ed.apply(&set(BrushUse::new(id.get()))).unwrap();
        assert!((angle(&ed) - 0.5).abs() < 1e-12, "Reset follows the brush");
        ed.undo().unwrap();
        assert!((angle(&ed) - 1.25).abs() < 1e-12, "one step");
        own.tweaks = Some(Box::new(locus_stroke::BrushTweaks {
            roundness: Some(7.0),
            ..Default::default()
        }));
        assert!(ed.apply(&set(own)).is_err());
    }

    /// #625: a copy of a line keeps its own settings, and removing the
    /// brush takes them off with it, in one step.
    #[test]
    fn a_lines_own_settings_are_copied_and_go_with_the_brush() {
        let (mut ed, l) = line_doc();
        let id = ed
            .apply(&Command::AddBrush {
                brush: nib(2.0),
                apply: vec![l],
            })
            .unwrap()
            .brushes[0];
        let mut own = BrushUse::new(id.get());
        own.tweaks = Some(Box::new(locus_stroke::BrushTweaks {
            angle: Some(1.25),
            ..Default::default()
        }));
        ed.apply(&Command::SetStyle {
            entities: vec![l],
            patch: StylePatch {
                brush: Some(Some(own.clone())),
                ..StylePatch::default()
            },
        })
        .unwrap();
        let e = ed.document().entity(l).unwrap().clone();
        let copy = ed
            .apply(&Command::AddEntity {
                layer: e.layer,
                construction: false,
                geom: e.geom.clone(),
                style: e.style.clone(),
            })
            .unwrap()
            .entities[0];
        let of = |ed: &Editor, id| ed.document().entity(id).unwrap().style.line.brush.clone();
        assert_eq!(of(&ed, copy), Some(own.clone()));
        ed.apply(&Command::RemoveBrush {
            id,
            replace_with_plain: true,
        })
        .unwrap();
        assert_eq!((of(&ed, l), of(&ed, copy)), (None, None));
        ed.undo().unwrap();
        assert_eq!((of(&ed, l), of(&ed, copy)), (Some(own.clone()), Some(own)));
    }

    #[test]
    fn a_brush_replaces_the_dash_and_profile_while_it_is_set() {
        let (mut ed, l) = line_doc();
        ed.apply(&Command::SetStyle {
            entities: vec![l],
            patch: StylePatch {
                profile: Some(Some(locus_stroke::ProfilePreset::Bulge.profile(0))),
                ..StylePatch::default()
            },
        })
        .unwrap();
        ed.apply(&Command::AddBrush {
            brush: nib(2.0),
            apply: vec![l],
        })
        .unwrap();
        let drawn = ed.document().drawn_style(ed.document().entity(l).unwrap());
        assert!(drawn.line.profile.is_none() && drawn.line.nib().is_some());
        // The profile is kept for when the brush is taken off.
        ed.apply(&Command::SetStyle {
            entities: vec![l],
            patch: StylePatch {
                brush: Some(None),
                ..StylePatch::default()
            },
        })
        .unwrap();
        let e = ed.document().entity(l).unwrap();
        assert!(e.style.line.varying().is_some());
    }

    #[test]
    fn a_brushed_line_expands_to_its_outline() {
        let (mut ed, l) = line_doc();
        ed.apply(&Command::AddBrush {
            brush: nib(2.0),
            apply: vec![l],
        })
        .unwrap();
        ed.apply(&Command::ExpandStyle {
            entities: vec![l],
            tol: crate::expand::DEFAULT_EXPAND_TOL,
            mode: crate::expand::ExpandMode::Outline,
        })
        .unwrap();
        let doc = ed.document();
        assert!(doc.entity(l).is_none());
        assert!(
            doc.entities()
                .iter()
                .all(|(_, e)| e.style.line.brush.is_none())
        );
        assert!(
            doc.entities()
                .iter()
                .any(|(_, e)| !matches!(e.geom, Geom::Point { .. }))
        );
    }

    /// A line a pen drew (pressure rising along it) with a nib whose size
    /// follows pressure (#688).
    fn pen_line() -> (Editor, EntityId) {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut style = Style::default();
        style.line.pressure = Some(locus_stroke::Pressure {
            points: vec![
                locus_stroke::PressurePoint::new(0.0, 0.0),
                locus_stroke::PressurePoint::new(1.0, 1.0),
            ],
        });
        let mut add = |geom, style: Style| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                geom,
                style,
            })
            .unwrap()
            .entities[0]
        };
        let a = add(Geom::Point { pos: Vec2::ZERO }, Style::default());
        let b = add(
            Geom::Point {
                pos: Vec2::new(30.0, 0.0),
            },
            Style::default(),
        );
        let l = add(Geom::Line { start: a, end: b }, style);
        let mut brush = nib(2.0);
        if let BrushKind::Calligraphic { variation, .. } = &mut brush.kind {
            *variation = Variation::Pressure { amount: 0.5 };
        }
        ed.apply(&Command::AddBrush {
            brush,
            apply: vec![l],
        })
        .unwrap();
        (ed, l)
    }

    /// The stroke is drawn from its stored pressure, Expand bakes the shape
    /// in and leaves no pressure behind, and taking the brush off keeps the
    /// pressure for a nib put on later (#688).
    #[test]
    fn a_pen_pressure_nib_draws_from_the_stored_pressure() {
        let (mut ed, l) = pen_line();
        let wide = |ed: &Editor, id| {
            let doc = ed.document();
            let drawn = doc.drawn_style(doc.entity(id).unwrap());
            assert!(drawn.line.pressure.is_some());
            let chain = locus_stroke::Chain {
                segs: vec![locus_region::Seg::Line {
                    a: Vec2::ZERO,
                    b: Vec2::new(30.0, 0.0),
                }],
                closed: false,
            };
            // The nib is 2 mm: 0.5 mm half-width at no pressure, 1.5 at full.
            let b = locus_stroke::bounds(&chain, drawn.width, &drawn.line).unwrap();
            (b.min.x, b.max.x)
        };
        let (lo, hi) = wide(&ed, l);
        // A fixed 2 mm nib at this angle reaches 0.9 mm; at full pressure 1.5×.
        assert!(lo < -1.2 && hi > 31.2, "{lo} {hi}");
        // Without the brush, the pressure is still there.
        ed.apply(&Command::SetStyle {
            entities: vec![l],
            patch: StylePatch {
                brush: Some(None),
                ..StylePatch::default()
            },
        })
        .unwrap();
        assert!(
            ed.document()
                .entity(l)
                .unwrap()
                .style
                .line
                .pressure
                .is_some()
        );
        ed.undo().unwrap();
        ed.apply(&Command::ExpandStyle {
            entities: vec![l],
            tol: crate::expand::DEFAULT_EXPAND_TOL,
            mode: crate::expand::ExpandMode::Outline,
        })
        .unwrap();
        let doc = ed.document();
        assert!(doc.entity(l).is_none());
        assert!(
            doc.entities()
                .iter()
                .all(|(_, e)| e.style.line.pressure.is_none() && e.style.line.brush.is_none())
        );
        // The outline is the varying nib's: it reaches 0.9 × 1.5 past the
        // heavy end and only 0.9 × 0.5 past the light one.
        let xs: Vec<f64> = doc
            .entities()
            .iter()
            .filter_map(|(_, e)| match e.geom {
                Geom::Point { pos } => Some(pos.x),
                _ => None,
            })
            .collect();
        let (min, max) = xs
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(*x), b.max(*x)));
        assert!(max > 31.2 && min > -0.6, "{min} {max}");
    }

    /// A translucent object draws its artwork cut so each point is painted
    /// once (#613); opaque, the brush is drawn as it is.
    #[test]
    fn a_translucent_object_draws_the_cut_artwork() {
        use locus_stroke::{ArtSeg, ArtShape, Artwork};
        let sq = |x: f64, c: [u8; 3]| ArtShape {
            loops: vec![
                [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)]
                    .iter()
                    .zip([(10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (0.0, 0.0)])
                    .map(|(a, b)| ArtSeg::Line {
                        a: Vec2::new(a.0 + x, a.1),
                        b: Vec2::new(b.0 + x, b.1),
                    })
                    .collect(),
            ],
            closed: false,
            width: None,
            colour: Some(c),
        };
        let brush = Brush {
            name: "Two".to_owned(),
            uid: 0,
            kind: BrushKind::Art {
                taper: Default::default(),
                art: Artwork {
                    length: 15.0,
                    shapes: vec![sq(0.0, [255, 0, 0]), sq(5.0, [0, 0, 255])],
                },
                fit: locus_stroke::ArtFit::Stretch,
                start_len: 0.0,
                end_len: 0.0,
                colour: locus_stroke::ArtColour::Keep,
            },
        };
        let mut doc = Document::new();
        doc.brushes.insert(BrushId::new(1), brush.clone());
        let mut style = Style::default();
        style.line.brush = Some(BrushUse::new(1));
        let drawn = |s: &Style| {
            doc.resolved(s.clone())
                .line
                .brush
                .and_then(|u| u.resolved)
                .map(|b| (*b).clone())
                .unwrap()
        };
        assert_eq!(drawn(&style), brush);
        style.opacity = 0.5;
        let cut = drawn(&style);
        assert_ne!(cut, brush);
        assert_eq!(Some(cut.clone()), brush.occluded());
        // Kept: asking again gives the same cut.
        assert_eq!(drawn(&style), cut);
    }
}
