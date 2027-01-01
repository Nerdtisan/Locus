// SPDX-License-Identifier: AGPL-3.0-or-later
//! A drawing with no halftone gives byte for byte the plotter and Engrave
//! files it gave before halftone dots could be marked (#1043): the golden
//! copies in `tests/fixtures/no_halftone/` were written by that code.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use locus_doc::region_fill::RegionFill;
use locus_doc::{
    Command, Document, Editor, EngraveMode, EngraveParams, EntityId, Geom, LayerProps, Operation,
    Style,
};
use locus_export::{prepare_for, to_dxf_model, to_svg_model};
use locus_geom::Vec2;

fn add(ed: &mut Editor, geom: Geom, width: f64) -> EntityId {
    ed.apply(&Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        style: Style {
            width,
            ..Style::default()
        },
        geom,
    })
    .unwrap()
    .entities[0]
}

/// A filled disc with a wide edge, and a square across it.
fn drawing(op: Operation) -> Document {
    let mut ed = Editor::new(Document::new());
    let center = add(&mut ed, Geom::Point { pos: Vec2::ZERO }, 0.25);
    add(
        &mut ed,
        Geom::Circle {
            center,
            radius: 12.0,
        },
        2.0,
    );
    let corners: Vec<EntityId> = [(5.0, 5.0), (25.0, 5.0), (25.0, 25.0), (5.0, 25.0)]
        .map(|(x, y)| {
            add(
                &mut ed,
                Geom::Point {
                    pos: Vec2::new(x, y),
                },
                0.25,
            )
        })
        .to_vec();
    for (i, &start) in corners.iter().enumerate() {
        let end = corners[(i + 1) % corners.len()];
        add(&mut ed, Geom::Line { start, end }, 0.3);
    }
    let regions = locus_doc::regions::regions(ed.document())
        .iter()
        .map(|r| r.key.clone())
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill::colour([200, 0, 0])),
    })
    .unwrap();
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props: LayerProps {
            operation: Some(op),
            ..Default::default()
        },
    })
    .unwrap();
    ed.document().clone()
}

fn golden(name: &str, got: &[u8]) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/no_halftone")
        .join(name);
    if std::env::var_os("LOCUS_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, got).unwrap();
    }
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    let want = std::fs::read(&path).unwrap();
    assert_eq!(
        text(got),
        text(&want),
        "{name} differs from its golden copy"
    );
}

#[test]
fn files_with_no_halftone_are_as_before() {
    let plotter = locus_export::profile::find("hpgl", &[]).unwrap();
    let engraving = Operation::Engrave(EngraveParams {
        mode: EngraveMode::LineFill,
        ..EngraveParams::default()
    });
    for (name, op, profile) in [
        ("plotter-draw", Operation::Draw, Some(&plotter)),
        ("plotter-engrave", engraving, Some(&plotter)),
        ("engrave", engraving, None),
    ] {
        let model = prepare_for(&drawing(op), false, profile).model;
        golden(&format!("{name}.svg"), &to_svg_model(&model));
        golden(&format!("{name}.dxf"), &to_dxf_model(&model));
    }
}
