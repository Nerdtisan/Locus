// SPDX-License-Identifier: AGPL-3.0-or-later
//! #1064: a layer with Export on gives the same file whether it is shown or
//! hidden (SPEC §6.3, #503).
#![allow(clippy::unwrap_used)]

use locus_doc::boolean::BooleanResult;
use locus_doc::halftone::{DotPattern, Halftone, Tone};
use locus_doc::region_fill::RegionFill;
use locus_doc::{
    Boolean, Command, Compensation, CutParams, Document, Editor, EngraveMode, EngraveParams, Geom,
    LayerProps, Operation,
};
use locus_export::{prepare, to_dxf_model, to_pdf_model, to_svg_model};
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey};

/// A circle of radius 5 at each of `xs`, on y = 0.
fn circles(xs: &[f64]) -> Editor {
    let mut ed = Editor::new(Document::new());
    for &x in xs {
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
            pos: Vec2::new(x, 0.0),
        });
        add(Geom::Circle {
            center,
            radius: 5.0,
        });
    }
    ed
}

fn keys(ed: &Editor) -> Vec<RegionKey> {
    locus_doc::regions::regions(ed.document())
        .into_iter()
        .map(|r| r.key)
        .collect()
}

fn set_layer(ed: &mut Editor, props: LayerProps) {
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props,
    })
    .unwrap();
}

fn operation(ed: &mut Editor, op: Operation) {
    set_layer(
        ed,
        LayerProps {
            operation: Some(op),
            ..Default::default()
        },
    );
}

fn cut() -> Operation {
    Operation::Cut(CutParams {
        kerf_width: 0.0,
        compensation: Compensation::None,
        passes: 1,
    })
}

/// Two overlapping circles joined into one shape on a Cut layer.
fn joined(op: BoolOp) -> Editor {
    let mut ed = circles(&[0.0, 6.0]);
    let at = |x: f64| {
        locus_doc::regions::regions(ed.document())
            .into_iter()
            .find(|r| r.contains(Vec2::new(x, 0.0)))
            .unwrap()
            .key
    };
    let (left, lens, right) = (at(-2.0), at(3.0), at(8.0));
    ed.apply(&Command::AddBoolean {
        boolean: Boolean {
            op,
            targets: vec![left, lens.clone()],
            tools: vec![lens, right],
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        },
    })
    .unwrap();
    operation(&mut ed, cut());
    ed
}

fn filled(fill: RegionFill, op: Option<Operation>) -> Editor {
    let mut ed = circles(&[0.0]);
    let regions = keys(&ed);
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(fill),
    })
    .unwrap();
    if let Some(op) = op {
        operation(&mut ed, op);
    }
    ed
}

/// The three files, and how many booleans the export couldn't work out.
fn written(ed: &Editor) -> (Vec<u8>, Vec<u8>, Vec<u8>, usize) {
    let m = prepare(ed.document(), false).model;
    let broken = m.layers.iter().map(|l| l.broken_booleans.len()).sum();
    (
        to_svg_model(&m),
        to_pdf_model(&m),
        to_dxf_model(&m),
        broken,
    )
}

fn same_hidden(mut ed: Editor) {
    let shown = written(&ed);
    set_layer(
        &mut ed,
        LayerProps {
            visible: Some(false),
            ..Default::default()
        },
    );
    let hidden = written(&ed);
    let same = [
        ("SVG", shown.0 == hidden.0),
        ("PDF", shown.1 == hidden.1),
        ("DXF", shown.2 == hidden.2),
        ("broken booleans", shown.3 == hidden.3),
    ];
    let differ: Vec<_> = same.iter().filter(|(_, s)| !s).map(|(n, _)| *n).collect();
    assert!(differ.is_empty(), "hidden differs in {differ:?}");
}

#[test]
fn a_hidden_union_exports_the_same() {
    same_hidden(joined(BoolOp::Union));
}

#[test]
fn a_hidden_subtract_exports_the_same() {
    same_hidden(joined(BoolOp::Subtract));
}

#[test]
fn a_hidden_fill_exports_the_same() {
    same_hidden(filled(RegionFill::colour([200, 0, 0]), None));
}

#[test]
fn a_hidden_hatch_exports_the_same() {
    let engrave = Operation::Engrave(EngraveParams {
        mode: EngraveMode::Hatch,
        hatch_spacing: 0.5,
        ..EngraveParams::default()
    });
    same_hidden(filled(RegionFill::colour([200, 0, 0]), Some(engrave)));
}

#[test]
fn hidden_halftone_holes_export_the_same() {
    let dots = Halftone {
        tone: Tone::Even,
        angle: 0.0,
        spacing: 2.0,
        smallest: 0.0,
        largest: 1.0,
        cut_holes: true,
        pattern: DotPattern::default(),
        ..Halftone::default()
    };
    let fill = RegionFill {
        halftone: Some(Box::new(dots)),
        ..RegionFill::colour([200, 0, 0])
    };
    same_hidden(filled(fill, Some(cut())));
}
