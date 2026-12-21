// SPDX-License-Identifier: AGPL-3.0-or-later

//! Artwork brushes in every writer (#431, SPEC §8): visual formats paint the
//! artwork in its colours, lines-only ones draw its outlines, and a pen
//! plotter draws its strokes as strokes and hatches its filled shapes.
#![allow(clippy::unwrap_used)]

use locus_doc::{
    ArtColour, ArtFit, ArtSeg, ArtShape, Artwork, Brush, BrushKind, Command, Document, Editor,
    EntityId, Geom, LayerProps, Operation, PatternFit, Span, StrokeStyles, Style,
    expand::ExpandMode,
};
use locus_export::{MachineProfile, prepare_for, to_dxf_model, to_pdf_model, to_svg_model};
use locus_geom::Vec2;

fn v(x: f64, y: f64) -> Vec2 {
    Vec2::new(x, y)
}

/// A red filled box, and a thin line beside it in the stroke's colour.
fn brush() -> Brush {
    let p = [v(0.0, -2.0), v(10.0, -2.0), v(10.0, 2.0), v(0.0, 2.0)];
    Brush {
        name: "Art".into(),
        uid: 0,
        kind: BrushKind::Art {
            taper: Default::default(),
            art: Artwork {
                length: 10.0,
                shapes: vec![
                    ArtShape {
                        loops: vec![
                            (0..4)
                                .map(|i| ArtSeg::Line {
                                    a: p[i],
                                    b: p[(i + 1) % 4],
                                })
                                .collect(),
                        ],
                        closed: true,
                        width: None,
                        colour: Some([255, 0, 0]),
                    },
                    ArtShape {
                        loops: vec![vec![ArtSeg::Line {
                            a: v(0.0, 4.0),
                            b: v(10.0, 4.0),
                        }]],
                        closed: false,
                        width: Some(0.3),
                        colour: None,
                    },
                ],
            },
            fit: ArtFit::Stretch,
            start_len: 0.0,
            end_len: 0.0,
            colour: ArtColour::Keep,
        },
    }
}

/// A 30 mm line drawn with the brush on a layer of `op`.
fn doc(op: Operation) -> (Editor, EntityId) {
    let mut ed = Editor::new(Document::new());
    let layer = Document::default_layer();
    ed.apply(&Command::SetLayerProps {
        id: layer,
        props: LayerProps {
            operation: Some(op),
            stroke_styles: Some(StrokeStyles::Styled),
            ..LayerProps::default()
        },
    })
    .unwrap();
    let mut add = |geom| {
        ed.apply(&Command::AddEntity {
            layer,
            construction: false,
            style: Style::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    };
    let start = add(Geom::Point { pos: v(50.0, 50.0) });
    let end = add(Geom::Point { pos: v(80.0, 50.0) });
    let id = add(Geom::Line { start, end });
    ed.apply(&Command::AddBrush {
        brush: brush(),
        apply: vec![id],
    })
    .unwrap();
    (ed, id)
}

fn model(ed: &Editor, p: Option<&MachineProfile>) -> locus_export::ExportModel {
    prepare_for(ed.document(), false, p).model
}

#[test]
fn visual_formats_paint_each_colour() {
    let (ed, _) = doc(Operation::Draw);
    let m = model(&ed, None);
    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    assert!(svg.contains("fill=\"#ff0000\""), "{svg}");
    assert_eq!(svg.matches("stroke=\"none\"").count(), 2, "{svg}");
    assert!(!to_pdf_model(&m).is_empty());
    // The page holds the artwork, not only the path.
    let b = m.visual_bounds().unwrap();
    assert!(b.max.y >= 54.15 && b.min.y <= 48.0);
}

#[test]
fn lines_only_formats_draw_its_outlines() {
    let (ed, _) = doc(Operation::Draw);
    let m = model(&ed, None);
    let paths = &m.as_written(None).layers[0].paths;
    assert_eq!(paths.len(), 2, "the box and the line's outline");
    assert!(paths.iter().all(|p| p.closed));
    assert!(!to_dxf_model(&m).is_empty());
}

#[test]
fn a_styled_machine_layer_cuts_its_outline() {
    let (ed, _) = doc(Operation::Cut(locus_doc::CutParams::default()));
    let m = model(&ed, None);
    let paths = &m.layers[0].paths;
    assert_eq!(paths.len(), 2);
    assert!(paths.iter().all(|p| p.closed));
}

/// #433: a pattern's tiles reach each format as artwork does.
#[test]
fn a_pattern_repeats_its_tile_in_every_format() {
    let (mut ed, _) = doc(Operation::Draw);
    let id = *ed.document().brushes().keys().next().unwrap();
    let BrushKind::Art { art, .. } = brush().kind else {
        unreachable!()
    };
    ed.apply(&Command::EditBrush {
        id,
        brush: Brush {
            kind: BrushKind::Pattern {
                mirror: false,
                offset: 0.0,
                side: art,
                outer: None,
                inner: None,
                start: None,
                end: None,
                fit: PatternFit::Stretch,
                spacing: 1.0,
                colour: ArtColour::Keep,
            },
            ..brush()
        },
    })
    .unwrap();
    let m = model(&ed, None);
    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    assert!(svg.contains("fill=\"#ff0000\""), "{svg}");
    // Three tiles on 30 mm: three boxes and three lines' outlines.
    assert_eq!(m.as_written(None).layers[0].paths.len(), 6);
    assert!(!to_dxf_model(&m).is_empty() && !to_pdf_model(&m).is_empty());
    let plotter = locus_export::profile::find("hpgl", &[]).unwrap();
    let m = model(&ed, Some(&plotter));
    let drawn = |p: &&locus_export::ExportPath| p.segs.len() == 1 && !p.closed;
    assert!(m.layers[0].paths.iter().filter(drawn).count() >= 3);
}

/// #432: so do a scatter brush's copies.
#[test]
fn a_scatter_repeats_its_artwork_in_every_format() {
    let (mut ed, _) = doc(Operation::Draw);
    let id = *ed.document().brushes().keys().next().unwrap();
    let BrushKind::Art { art, .. } = brush().kind else {
        unreachable!()
    };
    ed.apply(&Command::EditBrush {
        id,
        brush: Brush {
            kind: BrushKind::Scatter {
                side: Default::default(),
                art,
                size: Span::fixed(0.5),
                spacing: Span::fixed(10.0),
                offset: Span::fixed(0.0),
                rotation: Span::fixed(0.0),
                along: true,
                colour: ArtColour::Keep,
                jitter: locus_stroke::ColourJitter::Off,
                max_colours: locus_stroke::DEFAULT_MAX_COLOURS,
            },
            ..brush()
        },
    })
    .unwrap();
    let m = model(&ed, None);
    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    assert!(svg.contains("fill=\"#ff0000\""), "{svg}");
    // Four copies on 30 mm: four boxes and four lines' outlines.
    assert_eq!(m.as_written(None).layers[0].paths.len(), 8);
    assert!(!to_dxf_model(&m).is_empty() && !to_pdf_model(&m).is_empty());
    let plotter = locus_export::profile::find("hpgl", &[]).unwrap();
    let m = model(&ed, Some(&plotter));
    let drawn = |p: &&locus_export::ExportPath| p.segs.len() == 1 && !p.closed;
    assert!(m.layers[0].paths.iter().filter(drawn).count() >= 4);
}

#[test]
fn a_pen_plotter_draws_strokes_and_hatches_fills() {
    let (ed, _) = doc(Operation::Draw);
    let plotter = locus_export::profile::find("hpgl", &[]).unwrap();
    let m = model(&ed, Some(&plotter));
    let paint = |p: &locus_export::ExportPath| p.paint.clone().unwrap();
    let paths = &m.layers[0].paths;
    // The thin line once, along itself.
    let open: Vec<_> = paths
        .iter()
        .filter(|p| !p.closed && !paint(p).hatch)
        .collect();
    assert_eq!(open.len(), 1);
    assert!((open[0].start().y - 54.0).abs() < 1e-6);
    // The box: one outline inside its edge, and hatch, in red.
    let outline: Vec<_> = paths.iter().filter(|p| p.closed).collect();
    assert_eq!(outline.len(), 1);
    assert_eq!(paint(outline[0]).stroke, [255, 0, 0]);
    let hatch: Vec<_> = paths.iter().filter(|p| paint(p).hatch).collect();
    assert!(hatch.len() > 20);
    for p in hatch {
        assert_eq!(paint(p).stroke, [255, 0, 0]);
        assert!(p.bbox().unwrap().max.y < 52.0);
    }
}

#[test]
fn expand_gives_each_colour_its_own_curves() {
    for (mode, rest) in [(ExpandMode::Outline, 4), (ExpandMode::Centrelines, 1)] {
        let (mut ed, id) = doc(Operation::Draw);
        ed.apply(&Command::ExpandStyle {
            entities: vec![id],
            tol: 0.01,
            mode,
        })
        .unwrap();
        let d = ed.document();
        assert!(d.entity(id).is_none());
        let count = |red: bool| {
            d.entities()
                .iter()
                .filter(|(_, e)| !matches!(e.geom, Geom::Point { .. }))
                .filter(|(_, e)| (e.style.stroke == locus_doc::Stroke::Colour([255, 0, 0])) == red)
                .count()
        };
        assert_eq!(count(true), 4, "the box");
        // Two sides and two round caps, or the line itself.
        assert_eq!(count(false), rest, "{mode:?}");
        ed.undo().unwrap();
        assert!(ed.document().entity(id).is_some(), "one step");
    }
}

/// #622: a scatter brush taking its colours from a list paints each copy
/// in its colour in the visual formats and in Expand.
#[test]
fn jittered_copies_keep_their_colours() {
    let (mut ed, id) = doc(Operation::Draw);
    let brush_id = *ed.document().brushes().keys().next().unwrap();
    let BrushKind::Art { art, .. } = brush().kind else {
        unreachable!()
    };
    let colour = |rgb| locus_stroke::ListColour { rgb, weight: 1 };
    ed.apply(&Command::EditBrush {
        id: brush_id,
        brush: Brush {
            kind: BrushKind::Scatter {
                side: Default::default(),
                art,
                size: Span::fixed(0.5),
                spacing: Span::fixed(10.0),
                offset: Span::fixed(0.0),
                rotation: Span::fixed(0.0),
                along: true,
                colour: ArtColour::Keep,
                jitter: locus_stroke::ColourJitter::List {
                    colours: vec![colour([0, 170, 0]), colour([0, 0, 170])],
                    order: locus_stroke::ListOrder::InOrder,
                },
                max_colours: locus_stroke::DEFAULT_MAX_COLOURS,
            },
            ..brush()
        },
    })
    .unwrap();
    let m = model(&ed, None);
    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    // Four copies, each in one list colour, its red box included: one
    // path per colour, holding two copies' box and line (four loops).
    assert!(!svg.contains("#ff0000"), "{svg}");
    for fill in ["fill=\"#00aa00\"", "fill=\"#0000aa\""] {
        let path = svg.lines().find(|l| l.contains(fill)).unwrap();
        assert_eq!(svg.matches(fill).count(), 1, "{svg}");
        assert_eq!(path.matches(" Z").count(), 4, "{path}");
    }
    assert!(!to_dxf_model(&m).is_empty() && !to_pdf_model(&m).is_empty());
    ed.apply(&Command::ExpandStyle {
        entities: vec![id],
        tol: 0.01,
        mode: ExpandMode::Outline,
    })
    .unwrap();
    let d = ed.document();
    let count = |rgb| {
        d.entities()
            .iter()
            .filter(|(_, e)| !matches!(e.geom, Geom::Point { .. }))
            .filter(|(_, e)| e.style.stroke == locus_doc::Stroke::Colour(rgb))
            .count()
    };
    assert!(count([0, 170, 0]) > 0 && count([0, 0, 170]) > 0);
    assert_eq!(count([255, 0, 0]), 0);
}
