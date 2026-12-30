// SPDX-License-Identifier: AGPL-3.0-or-later

//! Generated hatch is never the user's duplicate or crossing (#777).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::gradient::{Gradient, GradientMachine};
use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, Editor, Fill, Geom, Style};
use locus_geom::Vec2;

fn hatched(always: bool) -> Gradient {
    let mut g = Gradient::linear_from([0, 0, 0]);
    g.machine = GradientMachine::Hatch {
        min_spacing: 1.0,
        max_spacing: 4.0,
        angle: 45.0,
    };
    g.hatch_always = always;
    g
}

/// #777: two gradient regions sharing an edge, with the same hatch
/// settings, hatch on one grid, so their lines can lie end to end or on
/// top of each other at the shared edge. Generated hatch is never a user's
/// duplicate or crossing.
#[test]
fn neighbouring_hatched_regions_report_no_duplicates() {
    let mut ed = Editor::new(Document::new());
    let l = Document::default_layer();
    let pt = |ed: &mut Editor, x: f64, y: f64| {
        ed.apply(&Command::AddEntity {
            layer: l,
            construction: false,
            geom: Geom::Point {
                pos: Vec2::new(x, y),
            },
            style: Style::default(),
        })
        .unwrap()
        .entities[0]
    };
    // Two 20 x 10 boxes side by side, sharing the edge at x = 20.
    let p: Vec<_> = [
        (0.0, 0.0),
        (20.0, 0.0),
        (40.0, 0.0),
        (40.0, 10.0),
        (20.0, 10.0),
        (0.0, 10.0),
    ]
    .iter()
    .map(|(x, y)| pt(&mut ed, *x, *y))
    .collect();
    for (a, b) in [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 0), (1, 4)] {
        ed.apply(&Command::AddEntity {
            layer: l,
            construction: false,
            geom: Geom::Line {
                start: p[a],
                end: p[b],
            },
            style: Style::default(),
        })
        .unwrap();
    }
    let keys: Vec<_> = locus_doc::regions::regions(ed.document())
        .iter()
        .map(|r| r.key.clone())
        .collect();
    assert_eq!(keys.len(), 2);
    // Hatch at 0 and 90 degrees runs along the shared edge's direction, or
    // across it; 45 crosses it.
    for angle in [0.0, 90.0, 45.0] {
        for key in &keys {
            let mut g = hatched(true);
            g.machine = GradientMachine::Hatch {
                min_spacing: 1.0,
                max_spacing: 4.0,
                angle,
            };
            ed.apply(&Command::SetRegionFill {
                regions: vec![key.clone()],
                fill: Some(RegionFill {
                    fill: Fill::Colour([0, 0, 0]),
                    opacity: 1.0,
                    gradient: Some(Box::new(g)),
                    halftone: None,
                }),
            })
            .unwrap();
        }
        {
            let p = locus_export::prepare(ed.document(), false);
            // Both boxes really are hatched, so the check below means something.
            let lines = p
                .model
                .layers
                .iter()
                .flat_map(|l| &l.paths)
                .filter(|p| p.paint.as_ref().is_some_and(|q| q.hatch))
                .count();
            assert!(lines > 10, "angle {angle}: {lines} hatch lines");
            // Crossings are only looked for on a layer that cuts (#900).
            let mut cut = p.model.clone();
            for l in &mut cut.layers {
                l.operation = locus_doc::OperationKind::Cut.default_operation();
            }
            let as_cut = locus_export::validate(&cut);
            let bad: Vec<_> = p
                .report
                .issues
                .iter()
                .chain(as_cut.of_kind(locus_export::IssueKind::SelfIntersection))
                .filter(|i| {
                    matches!(
                        i.kind,
                        locus_export::IssueKind::DuplicateSegment
                            | locus_export::IssueKind::SelfIntersection
                    )
                })
                .collect();
            assert!(bad.is_empty(), "angle {angle}: {bad:?}");
        }
    }
}
