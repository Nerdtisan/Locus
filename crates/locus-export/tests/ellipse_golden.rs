// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ellipse and ovoid export (#648, ADR 0023): each is one closed path of true
//! curves, with nothing from its construction geometry.
//! Regenerate with `LOCUS_UPDATE_GOLDEN=1`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::ellipse::{Made, ellipse, ovoid};
use locus_doc::{Command, Document, Editor, Style};
use locus_export::{collect, validate};
use locus_geom::Vec2;

fn check(name: &str, made: Made) {
    let mut ed = Editor::new(Document::new());
    ed.apply(&Command::Compound {
        label: name.to_owned(),
        commands: made.commands,
    })
    .unwrap();
    let doc = ed.into_document();

    let model = collect(&doc);
    assert_eq!(model.layers.len(), 1);
    assert_eq!(model.layers[0].paths.len(), 1);
    assert!(model.layers[0].paths[0].closed);
    assert_eq!(model.layers[0].paths[0].segs.len(), 4);
    let report = validate(&model);
    assert!(report.issues.is_empty(), "{:?}", report.issues);

    let svg = String::from_utf8(locus_export::to_svg(&doc)).unwrap();
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("{name}.svg"));
    if std::env::var_os("LOCUS_UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &svg).unwrap();
    }
    let golden = std::fs::read_to_string(&path).unwrap();
    assert_eq!(golden.replace("\r\n", "\n"), svg.replace("\r\n", "\n"));
}

#[test]
fn an_ellipse_exports_as_four_curves() {
    let made = ellipse(
        Document::new().next_id(),
        Document::default_layer(),
        false,
        &Style::default(),
        Vec2::new(60.0, 40.0),
        Vec2::new(50.0, 0.0),
        30.0,
    );
    check("ellipse", made.unwrap());
}

#[test]
fn an_ovoid_exports_as_four_arcs() {
    let made = ovoid(
        Document::new().next_id(),
        Document::default_layer(),
        false,
        &Style::default(),
        Vec2::new(70.0, 50.0),
        Vec2::new(60.0, 0.0),
        42.0,
        0.6,
    );
    check("ovoid", made.unwrap());
}
