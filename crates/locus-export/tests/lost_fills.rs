// SPDX-License-Identifier: AGPL-3.0-or-later
//! #889: which coloured areas a file won't have, for each layer operation
//! (SPEC §6.3, §7).
#![allow(clippy::unwrap_used)]

use locus_doc::gradient::{Gradient, GradientMachine};
use locus_doc::region_fill::RegionFill;
use locus_doc::{
    Command, Document, Editor, EngraveMode, Geom, LayerProps, Operation, OperationKind,
};
use locus_export::{collect, to_svg_model};
use locus_geom::Vec2;

/// A filled circle on the default layer, set to `op`.
fn circle(op: Operation, fill: Option<RegionFill>) -> Editor {
    let mut ed = Editor::new(Document::new());
    let layer = Document::default_layer();
    let mut add = |geom| {
        ed.apply(&Command::AddEntity {
            layer,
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
    add(Geom::Circle {
        center,
        radius: 5.0,
    });
    let regions = locus_doc::regions::regions(ed.document())
        .iter()
        .map(|r| r.key.clone())
        .collect();
    ed.apply(&Command::SetRegionFill { regions, fill }).unwrap();
    let props = LayerProps {
        operation: Some(op),
        ..Default::default()
    };
    ed.apply(&Command::SetLayerProps { id: layer, props })
        .unwrap();
    ed
}

fn red() -> Option<RegionFill> {
    Some(RegionFill::colour([200, 0, 0]))
}

fn hatched() -> Option<RegionFill> {
    let mut g = Gradient::linear_from([200, 0, 0]);
    g.machine = GradientMachine::Hatch {
        min_spacing: 0.5,
        max_spacing: 2.0,
        angle: 0.0,
    };
    Some(RegionFill {
        gradient: Some(Box::new(g)),
        ..RegionFill::colour([200, 0, 0])
    })
}

fn lost(ed: &Editor) -> usize {
    collect(ed.document())
        .lost_fills(None)
        .iter()
        .map(|(_, n)| n)
        .sum()
}

#[test]
fn every_operation_but_draw_loses_a_plain_colour() {
    for kind in OperationKind::ALL {
        let ed = circle(kind.default_operation(), red());
        let expected = match kind {
            OperationKind::Draw | OperationKind::Reference => 0,
            _ => 1,
        };
        assert_eq!(lost(&ed), expected, "{}", kind.name());
        let svg = to_svg_model(&collect(ed.document()));
        assert_eq!(
            String::from_utf8_lossy(&svg).contains("#c80000"),
            kind == OperationKind::Draw,
            "{}",
            kind.name()
        );
    }
}

#[test]
fn a_fill_that_is_off_is_not_counted() {
    let off = RegionFill {
        fill: locus_doc::Fill::Off([200, 0, 0]),
        ..RegionFill::colour([200, 0, 0])
    };
    let ed = circle(OperationKind::Cut.default_operation(), Some(off));
    assert_eq!(lost(&ed), 0);
}

#[test]
fn an_engraved_hatch_is_in_the_file_unless_the_layer_keeps_to_lines() {
    let engrave = |mode| {
        let mut op = OperationKind::Engrave.default_operation();
        let Operation::Engrave(p) = &mut op else {
            panic!("engrave");
        };
        p.mode = mode;
        op
    };
    for mode in EngraveMode::ALL {
        let ed = circle(engrave(mode), hatched());
        let expected = usize::from(mode == EngraveMode::Line);
        assert_eq!(lost(&ed), expected, "{mode:?}");
    }
    // Cut and the rest leave a hatched gradient's colour out too.
    let ed = circle(OperationKind::Cut.default_operation(), hatched());
    assert_eq!(lost(&ed), 1);
}

#[test]
fn an_export_of_a_selection_counts_only_its_own_areas() {
    let ed = circle(OperationKind::Cut.default_operation(), red());
    let model = collect(ed.document());
    let all = ed.document().entities().iter().map(|(id, _)| id).collect();
    assert_eq!(model.lost_fills(Some(&all)).len(), 1);
    assert!(model.lost_fills(Some(&Default::default())).is_empty());
}
