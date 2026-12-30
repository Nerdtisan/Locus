// SPDX-License-Identifier: AGPL-3.0-or-later

//! "Gradients as" at export (#649): SVG, PDF and PNG write each gradient as
//! it says, as the hatch lines of its own hatch settings, or both. Golden
//! SVG and PDF per mode; regenerate with `LOCUS_UPDATE_GOLDEN=1`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use locus_doc::gradient::{Gradient, GradientMachine};
use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, Editor, Fill, Geom, Style};
use locus_export::{
    GradientsAs, PngOptions, Resolution, prepare, to_pdf_model, to_png_model, to_svg_model,
};
use locus_geom::Vec2;

fn golden(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/gradient_lines")
        .join(name)
}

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

/// Three 20 x 10 mm rectangles side by side on the Draw layer: one with
/// hatch settings, one with hatch settings set to lines in every format,
/// one with none.
fn doc() -> Document {
    let mut ed = Editor::new(Document::new());
    let l = Document::default_layer();
    for (i, _) in (0..3).enumerate() {
        let x0 = i as f64 * 30.0;
        let pts: Vec<_> = [(0.0, 0.0), (20.0, 0.0), (20.0, 10.0), (0.0, 10.0)]
            .iter()
            .map(|(x, y)| {
                ed.apply(&Command::AddEntity {
                    layer: l,
                    construction: false,
                    geom: Geom::Point {
                        pos: Vec2::new(x0 + x, *y),
                    },
                    style: Style::default(),
                })
                .unwrap()
                .entities[0]
            })
            .collect();
        for k in 0..4 {
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                geom: Geom::Line {
                    start: pts[k],
                    end: pts[(k + 1) % 4],
                },
                style: Style::default(),
            })
            .unwrap();
        }
    }
    let gradients = [
        hatched(false),
        hatched(true),
        Gradient::linear_from([0, 0, 0]),
    ];
    let regions = locus_doc::regions::regions(ed.document());
    assert_eq!(regions.len(), 3);
    // Whatever order the regions come in, each gets one of the three.
    let keys: Vec<_> = regions.iter().map(|r| r.key.clone()).collect();
    for (key, g) in keys.into_iter().zip(gradients) {
        ed.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(RegionFill {
                fill: Fill::Colour([0, 0, 0]),
                opacity: 1.0,
                gradient: Some(Box::new(g)),
                halftone: None,
            }),
        })
        .unwrap();
    }
    ed.into_document()
}

fn modes() -> [(GradientsAs, &'static str); 3] {
    [
        (GradientsAs::Gradient, "gradient"),
        (GradientsAs::Lines, "lines"),
        (GradientsAs::Both, "both"),
    ]
}

fn model(mode: GradientsAs) -> (locus_export::ExportModel, usize) {
    let p = locus_export::prepare_with(&doc(), false, None, mode);
    (p.model, p.unhatched)
}

fn check(name: &str, bytes: &[u8]) {
    let path = golden(name);
    if std::env::var_os("LOCUS_UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, bytes).unwrap();
    }
    let want = std::fs::read(&path).unwrap();
    // Text goldens may have been checked out with CRLF.
    let want: Vec<u8> = if name.ends_with(".svg") {
        String::from_utf8(want)
            .unwrap()
            .replace("\r\n", "\n")
            .into_bytes()
    } else {
        want
    };
    assert!(bytes == want.as_slice(), "{name} differs from its golden");
}

/// The document as a file, for the CLI's tests (`locus-cli`'s fixtures).
#[test]
fn the_cli_fixture_is_this_document() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../locus-cli/tests/fixtures/gradients.locus");
    let text = locus_doc::file::save(&doc()).unwrap();
    if std::env::var_os("LOCUS_UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &text).unwrap();
    }
    let want = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(text, want);
}

#[test]
fn svg_matches_golden_in_each_mode() {
    for (mode, name) in modes() {
        let (m, _) = model(mode);
        check(&format!("{name}.svg"), &to_svg_model(&m));
    }
}

#[test]
fn pdf_matches_golden_in_each_mode() {
    for (mode, name) in modes() {
        let (m, _) = model(mode);
        check(&format!("{name}.pdf"), &to_pdf_model(&m));
    }
}

/// The default changes nothing: the model is the one `prepare` gave.
#[test]
fn gradient_mode_is_what_the_file_says() {
    let plain = prepare(&doc(), false).model;
    let (m, none) = model(GradientsAs::Gradient);
    assert_eq!(m, plain);
    assert_eq!(none, 0);
    // One is lines already (#599); the other two are fills.
    assert_eq!(m.fills.len(), 2);
}

#[test]
fn lines_replace_the_gradients_that_have_hatch_settings() {
    let (m, none) = model(GradientsAs::Lines);
    // Only the one with no hatch settings is still a fill, and it is counted.
    assert_eq!(m.fills.len(), 1);
    assert_eq!(none, 1);
    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    assert_eq!(svg.matches("<linearGradient").count(), 1, "{svg}");
}

#[test]
fn both_keeps_each_gradient_under_its_lines() {
    let (lines, _) = model(GradientsAs::Lines);
    let (both, none) = model(GradientsAs::Both);
    assert_eq!(both.fills.len(), 3);
    assert_eq!(none, 1);
    let count =
        |m: &locus_export::ExportModel| m.layers.iter().map(|l| l.paths.len()).sum::<usize>();
    // The same lines as "Lines" for the two hatched gradients.
    assert_eq!(count(&both), count(&lines));
    let svg = String::from_utf8(to_svg_model(&both)).unwrap();
    assert_eq!(svg.matches("<linearGradient").count(), 3, "{svg}");
}

#[test]
fn the_note_says_how_many_in_plain_words() {
    assert_eq!(
        locus_export::no_hatch_settings_note(1),
        "1 gradient has no hatch settings and stays a gradient"
    );
    assert_eq!(
        locus_export::no_hatch_settings_note(2),
        "2 gradients have no hatch settings and stay as gradients"
    );
}

/// PNG draws the lines at the export's resolution: a finer image has more
/// dark pixels in the line areas, and "Both" has the gradient under them.
#[test]
fn png_draws_the_lines_at_the_resolution() {
    let px = |mode, width| {
        let (m, _) = model(mode);
        let opts = PngOptions {
            resolution: Resolution::Width(width),
            background: locus_export::Background::White,
        };
        let bytes = to_png_model(&m, &opts).unwrap();
        assert!(bytes.starts_with(b"\x89PNG"));
        bytes
    };
    let g = px(GradientsAs::Gradient, 300);
    let l = px(GradientsAs::Lines, 300);
    let b = px(GradientsAs::Both, 300);
    assert_ne!(g, l);
    assert_ne!(l, b);
    assert_ne!(px(GradientsAs::Lines, 300), px(GradientsAs::Lines, 600));
}
