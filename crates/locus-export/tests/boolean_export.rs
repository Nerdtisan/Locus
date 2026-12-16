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
                follow: None,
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
                follow: None,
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

/// A source curve that also bounds a region outside the boolean is drawn
/// whole (owner, 2026-12-02); the result's outline then leaves that curve's
/// edges out, so a plotter doesn't trace them twice (owner's B2 step 8:
/// the "t" hole of a plate minus a letter of a text was plotted twice).
#[test]
fn a_kept_curve_is_not_plotted_twice() {
    // A 10 x 10 square split at x = 5, a hole of radius 1 in its left half.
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
    let mut pts = Vec::new();
    for (x, y) in [
        (0.0, 0.0),
        (5.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (5.0, 10.0),
        (0.0, 10.0),
    ] {
        pts.push(add(Geom::Point {
            pos: Vec2::new(x, y),
        }));
    }
    let mut line = |a: usize, b: usize| {
        add(Geom::Line {
            start: pts[a],
            end: pts[b],
        })
    };
    let left = [line(0, 1), line(4, 5), line(5, 0)];
    let split = line(1, 4);
    for (a, b) in [(1, 2), (2, 3), (3, 4)] {
        line(a, b);
    }
    let center = add(Geom::Point {
        pos: Vec2::new(2.5, 5.0),
    });
    let hole = add(Geom::Circle {
        center,
        radius: 1.0,
    });
    let regions = locus_doc::regions::regions(ed.document());
    let at = |x: f64, y: f64| {
        regions
            .iter()
            .find(|r| r.contains(Vec2::new(x, y)))
            .unwrap()
            .key
            .clone()
    };
    // The left half minus its hole: the split line still bounds the
    // right half, which isn't a source, so it is drawn whole.
    let id = ed
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Subtract,
                targets: vec![at(1.0, 1.0), at(2.5, 5.0)],
                tools: vec![at(2.5, 5.0)],
                result: Some(BooleanResult {
                    style: Default::default(),
                    keep_sources: false,
                }),
                follow: None,
            },
        })
        .unwrap()
        .booleans[0];
    let tag = EntityId::new(id.get());
    let result = |ed: &Editor| -> Vec<locus_export::pipeline::ExportPath> {
        let m = prepare(ed.document(), false).model;
        let all: Vec<_> = m.layers.iter().flat_map(|l| &l.paths).collect();
        // The split line is drawn once, on its own.
        assert_eq!(
            all.iter().filter(|p| p.entities().contains(&split)).count(),
            1
        );
        all.into_iter()
            .filter(|p| p.entities().contains(&tag))
            .cloned()
            .collect()
    };
    let paths = result(&ed);
    let m = prepare(ed.document(), false).model;
    for e in left.iter().chain([&hole]) {
        assert!(!entities(&m).contains(e), "{e:?}");
    }
    // The hole, closed; the left half's other three sides, open; nothing
    // along the split line.
    assert_eq!(paths.len(), 2, "{paths:?}");
    let closed: Vec<_> = paths.iter().filter(|p| p.closed).collect();
    assert_eq!(closed.len(), 1);
    assert!(matches!(closed[0].segs[0].shape, Shape::Circle(_)));
    let open = paths.iter().find(|p| !p.closed).unwrap();
    assert_eq!(open.segs.len(), 3);
    assert!(open.segs.iter().all(|s| match s.shape {
        Shape::Line(l) => (l.a.x - 5.0).abs() > 1e-9 || (l.b.x - 5.0).abs() > 1e-9,
        _ => false,
    }));
    // Joined end to end.
    for w in open.segs.windows(2) {
        assert!(w[0].end().distance(w[1].start()) < 1e-9, "{:?}", open.segs);
    }
    // With Keep sources both are drawn, on purpose: the whole loop.
    let mut b = ed.document().booleans()[&id].clone();
    b.result.as_mut().unwrap().keep_sources = true;
    ed.apply(&Command::SetBooleanResult {
        id,
        result: b.result,
    })
    .unwrap();
    let paths = result(&ed);
    assert_eq!(paths.len(), 2);
    assert!(paths.iter().all(|p| p.closed));
    assert!(paths.iter().any(|p| p.segs.len() == 4));
}

/// **Show outline** off on a result (#698): its fill goes out, its outline
/// doesn't, and an Engrave layer still engraves inside.
#[test]
fn a_results_outline_can_be_hidden() {
    let (mut ed, _, id) = crescent(false);
    let mut result = ed.document().boolean(id).unwrap().result.clone().unwrap();
    result.style.stroke_off = true;
    ed.apply(&Command::SetBooleanResult {
        id,
        result: Some(result),
    })
    .unwrap();
    let m = prepare(ed.document(), false).model;
    assert!(entities(&m).is_empty());
    assert_eq!(m.fills.len(), 1);
    assert_eq!(
        m.layers[0].unstroked[0].entities,
        vec![EntityId::new(id.get())]
    );
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props: LayerProps {
            operation: Some(Operation::Engrave(EngraveParams {
                mode: EngraveMode::Fill,
                hatch_spacing: 0.5,
                ..EngraveParams::default()
            })),
            ..LayerProps::default()
        },
    })
    .unwrap();
    let m = prepare(ed.document(), false).model;
    assert!(m.layers[0].paths.len() > 5);
    assert!(m.layers[0].paths.iter().all(|p| !p.closed));
}

// --- #708: a boolean that follows its shapes, pulled apart ---------------

/// Two circles of radius 5 at x = 0 and x = 6 and a following `op` of them,
/// with the second then moved to x = 100. Returns the circles.
fn pulled_apart(op: BoolOp) -> (locus_doc::Sketcher, Vec<EntityId>) {
    let mut s = locus_doc::Sketcher::new(Document::new());
    let mut circles = Vec::new();
    let mut centres = Vec::new();
    for x in [0.0, 6.0] {
        let mut add = |geom| {
            s.apply(&Command::AddEntity {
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
        centres.push(center);
        circles.push(add(Geom::Circle {
            center,
            radius: 5.0,
        }));
    }
    let shape = |x: f64| -> Vec<locus_region::RegionKey> {
        let at = s
            .regions()
            .iter()
            .find(|r| r.contains(Vec2::new(x, 0.0)))
            .unwrap();
        s.shapes()
            .grow(&[at.key.clone()].into_iter().collect())
            .into_iter()
            .collect()
    };
    let boolean = Boolean {
        op,
        targets: shape(-4.0),
        tools: shape(10.0),
        result: Some(BooleanResult {
            style: Default::default(),
            keep_sources: false,
        }),
        follow: None,
    };
    let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
    s.apply(&Command::SetBooleanFollow { id, on: true })
        .unwrap();
    s.apply(&Command::ModifyEntity {
        id: centres[1],
        geom: Geom::Point {
            pos: Vec2::new(100.0, 0.0),
        },
    })
    .unwrap();
    (s, circles)
}

#[test]
fn an_empty_intersect_is_in_the_export_check() {
    let (s, circles) = pulled_apart(BoolOp::Intersect);
    let m = prepare(s.document(), false).model;
    // Both circles go out as they are.
    assert_eq!(entities(&m), circles);
    let report = locus_export::validate::validate(&m);
    let found: Vec<_> = report
        .of_kind(locus_export::validate::IssueKind::EmptyIntersect)
        .collect();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].entities, circles);
    assert!(found[0].message.contains("don't overlap"));
}

#[test]
fn a_subtract_pulled_apart_exports_the_first_shape_alone() {
    let (s, circles) = pulled_apart(BoolOp::Subtract);
    let m = prepare(s.document(), false).model;
    let out = entities(&m);
    assert!(!circles.iter().any(|c| out.contains(c)), "{out:?}");
    let paths: Vec<_> = m.layers.iter().flat_map(|l| &l.paths).collect();
    assert_eq!(paths.len(), 1);
    let report = locus_export::validate::validate(&m);
    assert_eq!(
        report
            .of_kind(locus_export::validate::IssueKind::EmptyIntersect)
            .count(),
        0
    );
}
