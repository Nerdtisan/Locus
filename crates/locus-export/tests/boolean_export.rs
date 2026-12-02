// SPDX-License-Identifier: AGPL-3.0-or-later
//! A document boolean (SPEC 6.3) is a recipe and a canvas overlay: no
//! exporter reads it (#602). Files made so must keep exporting like this
//! when its result becomes a shape: a boolean without one (every file
//! before v43) keeps exporting its sources.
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

// --- #602: with its result on, the result replaces its sources -----------

use locus_doc::boolean::BooleanResult;
use locus_doc::{EngraveMode, EngraveParams, EntityId, LayerProps, Operation};
use locus_export::pipeline::Shape;

/// Two filled circles of radius 5 at x = 0 and x = 6, and a Subtract of the
/// right one from the left, its result on and filled blue.
fn crescent(keep_sources: bool) -> (Editor, Vec<EntityId>, locus_doc::BooleanId) {
    let mut ed = Editor::new(Document::new());
    let mut circles = Vec::new();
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
        circles.push(add(Geom::Circle {
            center,
            radius: 5.0,
        }));
    }
    let regions = locus_doc::regions::regions(ed.document());
    let at = |x: f64| {
        regions
            .iter()
            .find(|r| r.contains(Vec2::new(x, 0.0)))
            .unwrap()
            .key
            .clone()
    };
    ed.apply(&Command::SetRegionFill {
        regions: regions.iter().map(|r| r.key.clone()).collect(),
        fill: Some(RegionFill::colour([200, 0, 0])),
    })
    .unwrap();
    let id = ed
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Subtract,
                targets: vec![at(-2.0), at(3.0)],
                tools: vec![at(3.0), at(8.0)],
                result: Some(BooleanResult {
                    style: Default::default(),
                    keep_sources,
                }),
            },
        })
        .unwrap()
        .booleans[0];
    ed.apply(&Command::SetRegionFill {
        regions: vec![locus_region::RegionKey {
            bounds: vec![id.get()],
            index: 0,
        }],
        fill: Some(RegionFill::colour([0, 0, 200])),
    })
    .unwrap();
    (ed, circles, id)
}

fn entities(m: &locus_export::ExportModel) -> Vec<EntityId> {
    let mut v: Vec<EntityId> = m
        .layers
        .iter()
        .flat_map(|l| &l.paths)
        .flat_map(|p| p.entities())
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

#[test]
fn a_result_replaces_its_sources_in_every_export() {
    let (ed, circles, id) = crescent(false);
    let m = prepare(ed.document(), false).model;
    // One closed path, the crescent, drawn as the boolean's; no circle.
    assert_eq!(entities(&m), vec![EntityId::new(id.get())]);
    let paths: Vec<_> = m.layers.iter().flat_map(|l| &l.paths).collect();
    assert_eq!(paths.len(), 1);
    assert!(paths[0].closed);
    // True arcs, not flattened.
    assert_eq!(paths[0].segs.len(), 2);
    assert!(
        paths[0]
            .segs
            .iter()
            .all(|s| matches!(s.shape, Shape::Arc(_)))
    );
    // Only the result's fill, blue; the sources' red ones are gone.
    assert_eq!(m.fills.len(), 1);
    assert_eq!(m.fills[0].colour, [0, 0, 200]);
    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    assert!(!svg.contains("<circle"), "{svg}");
    let dxf = String::from_utf8(to_dxf_model(&m)).unwrap();
    assert!(dxf.contains("ARC") && !dxf.contains("CIRCLE"));
    assert!(to_pdf_model(&m).len() > 100);
    to_png_model(&m, &PngOptions::default()).unwrap();
    // An export of the selection keeps the result with any source.
    let only = m.only(&[circles[1]].into_iter().collect());
    assert_eq!(entities(&only), vec![EntityId::new(id.get())]);
    assert_eq!(only.fills.len(), 1);
}

#[test]
fn keep_sources_exports_both() {
    let (ed, circles, id) = crescent(true);
    let m = prepare(ed.document(), false).model;
    let mut want = vec![circles[0], circles[1], EntityId::new(id.get())];
    want.sort_unstable();
    assert_eq!(entities(&m), want);
    assert_eq!(m.fills.len(), 4);
}

#[test]
fn cut_and_engrave_use_the_result() {
    let (mut ed, _, id) = crescent(false);
    for op in [
        Operation::Cut(Default::default()),
        Operation::Engrave(EngraveParams {
            mode: EngraveMode::Fill,
            hatch_spacing: 0.5,
            hatch_angle: 0.0,
            ..EngraveParams::default()
        }),
    ] {
        let engrave = matches!(op, Operation::Engrave(_));
        ed.apply(&Command::SetLayerProps {
            id: Document::default_layer(),
            props: LayerProps {
                operation: Some(op),
                ..LayerProps::default()
            },
        })
        .unwrap();
        let m = prepare(ed.document(), false).model;
        let paths: Vec<_> = m.layers.iter().flat_map(|l| &l.paths).collect();
        if !engrave {
            assert_eq!(entities(&m), vec![EntityId::new(id.get())]);
            assert_eq!(paths.len(), 1);
            continue;
        }
        // The hatch fills the crescent only: no line reaches into the
        // right circle (x > 1 inside it would be the lens or beyond).
        assert!(paths.len() > 10);
        for p in paths {
            for s in &p.segs {
                if let Shape::Line(l) = s.shape {
                    let mid = l.a.lerp(l.b, 0.5);
                    assert!((mid - Vec2::new(6.0, 0.0)).length() >= 5.0 - 1e-6, "{l:?}");
                }
            }
        }
    }
}

/// A result that fails (a source deleted) replaces nothing: every
/// remaining source exports as it is.
#[test]
fn a_failed_result_drops_nothing() {
    let (mut ed, circles, _) = crescent(false);
    ed.apply(&Command::DeleteEntity { id: circles[1] }).unwrap();
    let m = prepare(ed.document(), false).model;
    assert_eq!(entities(&m), vec![circles[0]]);
}
