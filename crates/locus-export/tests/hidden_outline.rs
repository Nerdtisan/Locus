// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fill only (#698): an object whose outline is hidden still bounds its
//! region, so the fill is written, but its outline is not drawn, cut or
//! plotted, and the validator says so.
#![allow(clippy::unwrap_used)]

use locus_doc::region_fill::RegionFill;
use locus_doc::style::StylePatch;
use locus_doc::{Command, Document, Editor, EntityId, Geom, LayerProps, Operation};
use locus_export::validate::{HIDDEN_STROKE, IssueKind};
use locus_export::{PngOptions, prepare, to_dxf_model, to_pdf_model, to_png_model, to_svg_model};
use locus_geom::Vec2;

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap()
}

/// A circle of radius 5 whose region is filled red.
fn filled_circle() -> (Editor, EntityId) {
    let mut ed = Editor::new(Document::new());
    let mut add = |geom| {
        ed.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    };
    let center = add(Geom::Point {
        pos: Vec2::new(0.0, 0.0),
    });
    let circle = add(Geom::Circle {
        center,
        radius: 5.0,
    });
    let regions: Vec<_> = locus_doc::regions::regions(ed.document())
        .into_iter()
        .map(|r| r.key)
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill::colour([200, 0, 0])),
    })
    .unwrap();
    (ed, circle)
}

fn hide(ed: &mut Editor, id: EntityId) {
    ed.apply(&Command::SetStyle {
        entities: vec![id],
        patch: StylePatch {
            stroke_on: Some(false),
            ..Default::default()
        },
    })
    .unwrap();
}

#[test]
fn a_hidden_outline_writes_its_fill_and_no_stroke() {
    let (mut ed, circle) = filled_circle();
    let shown = text(to_svg_model(&prepare(ed.document(), false).model));
    assert!(shown.contains("<circle"), "the outline: {shown}");

    hide(&mut ed, circle);
    let p = prepare(ed.document(), false);
    let m = &p.model;
    assert!(m.layers.iter().all(|l| l.paths.is_empty()));
    assert_eq!(m.layers[0].unstroked, vec![circle]);
    assert_eq!(m.fills.len(), 1);
    assert!(!m.is_empty(), "a fill alone is still something to write");
    // The page still frames the fill.
    let b = m.bounds().unwrap();
    assert!((b.max.x - b.min.x - 10.0).abs() < 1e-6, "{b:?}");

    let svg = text(to_svg_model(m));
    assert_eq!(svg.matches("<path").count(), 1, "the fill: {svg}");
    assert!(!svg.contains("<circle"), "no outline: {svg}");
    assert!(svg.contains("#c80000"), "{svg}");
    assert!(!to_pdf_model(m).is_empty());
    to_png_model(m, &PngOptions::default()).unwrap();

    // A note, never a problem: nothing blocks the export.
    let notes: Vec<_> = p.report.of_kind(IssueKind::HiddenStroke).collect();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].severity, HIDDEN_STROKE);
    assert_eq!(notes[0].entities, vec![circle]);
    assert!(!p.blocked());
    let c = p.report.counts();
    assert_eq!((c.errors, c.warnings, c.notes), (0, 0, 1));
}

#[test]
fn a_hidden_outline_on_a_cut_layer_is_not_cut() {
    let (mut ed, circle) = filled_circle();
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props: LayerProps {
            operation: Some(Operation::Cut(Default::default())),
            ..LayerProps::default()
        },
    })
    .unwrap();
    assert!(text(to_dxf_model(&prepare(ed.document(), false).model)).contains("CIRCLE"));

    hide(&mut ed, circle);
    let p = prepare(ed.document(), false);
    assert!(!text(to_dxf_model(&p.model)).contains("CIRCLE"));
    let note = p.report.of_kind(IssueKind::HiddenStroke).next().unwrap();
    assert!(
        note.message.contains("isn't cut or marked"),
        "{}",
        note.message
    );
}

#[test]
fn showing_the_outline_again_restores_the_export() {
    let (mut ed, circle) = filled_circle();
    let before = to_svg_model(&prepare(ed.document(), false).model);
    hide(&mut ed, circle);
    ed.apply(&Command::SetStyle {
        entities: vec![circle],
        patch: StylePatch {
            stroke_on: Some(true),
            ..Default::default()
        },
    })
    .unwrap();
    assert_eq!(to_svg_model(&prepare(ed.document(), false).model), before);
    assert!(ed.document().entity(circle).unwrap().style.is_default());
}
