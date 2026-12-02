// SPDX-License-Identifier: AGPL-3.0-or-later
//! A document boolean (SPEC 6.3) is a recipe and a canvas overlay: no
//! exporter reads it (#602). Files made so must keep exporting like this
//! when its result becomes a shape.
#![allow(clippy::unwrap_used)]

use locus_doc::region_fill::RegionFill;
use locus_doc::{Boolean, Command, Document, Editor, Geom};
use locus_export::{PngOptions, prepare, to_dxf_model, to_pdf_model, to_png_model, to_svg_model};
use locus_geom::Vec2;
use locus_region::BoolOp;

#[test]
fn a_boolean_does_not_change_the_export_today() {
    let mut ed = Editor::new(Document::new());
    for x in [0.0, 6.0] {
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
    let regions: Vec<_> = locus_doc::regions::regions(ed.document())
        .into_iter()
        .map(|r| r.key)
        .collect();
    assert_eq!(regions.len(), 3);
    ed.apply(&Command::SetRegionFill {
        regions: regions.clone(),
        fill: Some(RegionFill::colour([200, 0, 0])),
    })
    .unwrap();
    let write = |doc: &Document| {
        let m = prepare(doc, false).model;
        (
            to_svg_model(&m),
            to_pdf_model(&m),
            to_dxf_model(&m),
            to_png_model(&m, &PngOptions::default()).unwrap(),
            m,
        )
    };
    let before = write(ed.document());
    for op in [BoolOp::Union, BoolOp::Subtract, BoolOp::Intersect] {
        ed.apply(&Command::AddBoolean {
            boolean: Boolean {
                op,
                targets: regions[..1].to_vec(),
                tools: regions[1..].to_vec(),
                result: None,
            },
        })
        .unwrap();
        assert!(write(ed.document()) == before, "{op:?}");
    }
    assert_eq!(ed.document().booleans().len(), 3);
}
