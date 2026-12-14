// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fill only (#698): an object whose outline is hidden still bounds its
//! region, so the fill is written, but its outline is not drawn, cut or
//! plotted, and the validator says so.
#![allow(clippy::unwrap_used)]

use locus_doc::gradient::{Gradient, GradientMachine};
use locus_doc::region_fill::RegionFill;
use locus_doc::style::StylePatch;
use locus_doc::{
    Command, Document, Editor, EngraveMode, EngraveParams, EntityId, Geom, LayerProps, Operation,
};
use locus_export::profile::{MachineKind, MachineProfile};
use locus_export::validate::{IssueKind, Severity};
use locus_export::{
    PngOptions, Prepared, prepare, prepare_for, split_layers, to_dxf_model, to_pdf_model,
    to_png_model, to_svg_model,
};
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
    assert_eq!(m.layers[0].unstroked[0].entities, vec![circle]);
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
    assert_eq!(notes[0].severity, Severity::Info);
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
    assert_eq!(note.severity, Severity::Warning, "nothing is cut");
    assert!(note.message.contains("cut or marked"), "{}", note.message);
    assert!(!p.blocked());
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

fn operation(ed: &mut Editor, op: Operation) {
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props: LayerProps {
            operation: Some(op),
            ..LayerProps::default()
        },
    })
    .unwrap();
}

/// Fill the only region with a gradient that machines hatch.
fn hatch(ed: &mut Editor) {
    let mut g = Gradient::linear_from([0, 0, 0]);
    g.machine = GradientMachine::Hatch {
        min_spacing: 0.5,
        max_spacing: 4.0,
        angle: 90.0,
    };
    let regions = locus_doc::regions::regions(ed.document())
        .into_iter()
        .map(|r| r.key)
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill {
            gradient: Some(Box::new(g)),
            ..RegionFill::colour([0, 0, 0])
        }),
    })
    .unwrap();
}

fn severities(p: &Prepared) -> Vec<Severity> {
    assert!(!p.blocked());
    p.report
        .of_kind(IssueKind::HiddenStroke)
        .map(|i| i.severity)
        .collect()
}

/// A profile whose format is `format`.
fn profile(machine: MachineKind, format: &str) -> MachineProfile {
    let mut p = locus_export::profile::presets().remove(0);
    p.machine = machine;
    p.format = format.into();
    p
}

/// Owner decision 2026-12-14: a note while the fill or hatch still reaches
/// the machine, a warning when nothing of the shape does.
#[test]
fn a_plain_fill_counts_only_where_fills_go_out() {
    let (mut ed, circle) = filled_circle();
    hide(&mut ed, circle);
    let on = |m, f| severities(&prepare_for(ed.document(), false, Some(&profile(m, f))));
    assert_eq!(on(MachineKind::Generic, "svg"), [Severity::Info]);
    assert_eq!(on(MachineKind::Generic, "dxf"), [Severity::Warning]);
    assert_eq!(on(MachineKind::Plotter, "svg"), [Severity::Warning]);
}

#[test]
fn a_hatch_reaches_machines_that_take_lines() {
    let (mut ed, circle) = filled_circle();
    hatch(&mut ed);
    hide(&mut ed, circle);
    let dxf = profile(MachineKind::Generic, "dxf");
    let p = prepare_for(ed.document(), false, Some(&dxf));
    assert_eq!(severities(&p), [Severity::Info]);
    assert!(text(to_dxf_model(&p.model)).contains("LINE"));
    let plotter = profile(MachineKind::Plotter, "svg");
    let p = prepare_for(ed.document(), false, Some(&plotter));
    assert_eq!(severities(&p), [Severity::Info]);
    assert!(!p.model.layers[0].paths.is_empty());
}

#[test]
fn an_engrave_layer_still_engraves_the_hatch() {
    let (mut ed, circle) = filled_circle();
    hide(&mut ed, circle);
    let engrave = |mode| {
        Operation::Engrave(EngraveParams {
            mode,
            ..EngraveParams::default()
        })
    };
    operation(&mut ed, engrave(EngraveMode::Fill));
    let p = prepare(ed.document(), false);
    assert_eq!(
        severities(&p),
        [Severity::Warning],
        "a colour isn't engraved"
    );
    assert!(p.model.layers[0].paths.is_empty());

    hatch(&mut ed);
    let p = prepare(ed.document(), false);
    assert_eq!(severities(&p), [Severity::Info]);
    assert!(!p.model.layers[0].paths.is_empty());

    // Line mode fills nothing.
    operation(&mut ed, engrave(EngraveMode::Line));
    let p = prepare(ed.document(), false);
    assert_eq!(severities(&p), [Severity::Warning]);
    assert!(p.model.layers[0].paths.is_empty());
}

#[test]
fn score_layers_warn_and_no_fill_warns_anywhere() {
    let (mut ed, circle) = filled_circle();
    hide(&mut ed, circle);
    operation(&mut ed, Operation::Score);
    assert_eq!(
        severities(&prepare(ed.document(), false)),
        [Severity::Warning]
    );
    operation(&mut ed, Operation::Draw);
    assert_eq!(severities(&prepare(ed.document(), false)), [Severity::Info]);
    let regions = locus_doc::regions::regions(ed.document())
        .into_iter()
        .map(|r| r.key)
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: None,
    })
    .unwrap();
    assert_eq!(
        severities(&prepare(ed.document(), false)),
        [Severity::Warning]
    );
}

/// A hidden side of a shape whose other sides are drawn: the shape goes out.
/// Alone, the same line is a warning.
#[test]
fn a_hidden_side_belongs_to_its_drawn_shape() {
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
    let mut line = |a: (f64, f64), b: (f64, f64)| {
        let start = add(Geom::Point {
            pos: Vec2::new(a.0, a.1),
        });
        let end = add(Geom::Point {
            pos: Vec2::new(b.0, b.1),
        });
        add(Geom::Line { start, end })
    };
    let side = line((0.0, 0.0), (10.0, 0.0));
    line((10.0, 0.0), (10.0, 10.0));
    let alone = line((30.0, 0.0), (40.0, 0.0));
    hide(&mut ed, side);
    hide(&mut ed, alone);
    let p = prepare(ed.document(), false);
    let found: Vec<_> = p
        .report
        .of_kind(IssueKind::HiddenStroke)
        .map(|i| (i.severity, i.entities.clone()))
        .collect();
    assert_eq!(
        found,
        [
            (Severity::Warning, vec![alone]),
            (Severity::Info, vec![side])
        ]
    );
}

#[test]
fn one_file_per_layer_keeps_a_layer_of_fills() {
    let (mut ed, circle) = filled_circle();
    hide(&mut ed, circle);
    let files = split_layers(&prepare(ed.document(), false).model);
    assert_eq!(files.len(), 1);
    assert!(text(to_svg_model(&files[0].model)).contains("#c80000"));
}
