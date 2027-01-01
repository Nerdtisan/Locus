// SPDX-License-Identifier: AGPL-3.0-or-later
//! **Cover layers below** in export (#875): the covering layer's fills paint
//! over the lines of the layers beneath it, and no machine line.
#![allow(clippy::unwrap_used)]

use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, Editor, Geom, LayerId, LayerProps, OperationKind, Style};
use locus_export::{
    IssueKind, PngOptions, prepare, to_pdf_model, to_png_model, to_svg_model, validate,
};
use locus_geom::Vec2;

const L1: LayerId = Document::default_layer();
const CYAN: [u8; 3] = [0, 255, 255];
const WHITE_PAGE: [u8; 3] = [0, 0, 0];

fn square(ed: &mut Editor, layer: LayerId, lo: f64, hi: f64, style: Style) {
    let mut add = |geom| {
        ed.apply(&Command::AddEntity {
            layer,
            construction: false,
            geom,
            style: style.clone(),
        })
        .unwrap()
        .entities[0]
    };
    let p: Vec<_> = [(lo, lo), (hi, lo), (hi, hi), (lo, hi)]
        .into_iter()
        .map(|(x, y)| {
            add(Geom::Point {
                pos: Vec2::new(x, y),
            })
        })
        .collect();
    for i in 0..4 {
        add(Geom::Line {
            start: p[i],
            end: p[(i + 1) % 4],
        });
    }
}

fn layer(ed: &mut Editor, kind: OperationKind) -> LayerId {
    ed.apply(&Command::AddLayer {
        name: format!("{kind:?}"),
        colour: [0, 0, 0],
        operation: kind.default_operation(),
    })
    .unwrap()
    .layers[0]
}

fn fill(ed: &mut Editor, id: LayerId, colour: [u8; 3]) {
    let regions = locus_doc::regions::regions(ed.document())
        .into_iter()
        .filter(|r| locus_doc::regions::layer_of(ed.document(), r) == Some(id))
        .map(|r| r.key)
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill::colour(colour)),
    })
    .unwrap();
}

fn set(ed: &mut Editor, id: LayerId, props: LayerProps) {
    ed.apply(&Command::SetLayerProps { id, props }).unwrap();
}

fn cover(ed: &mut Editor, id: LayerId) {
    set(
        ed,
        id,
        LayerProps {
            cover_below: Some(true),
            ..Default::default()
        },
    );
}

/// A square outline on layer 1, and a cyan square over its corner on a
/// second layer.
fn doc() -> (Editor, LayerId) {
    let mut ed = Editor::new(Document::new());
    let top = layer(&mut ed, OperationKind::Draw);
    square(&mut ed, L1, 0.0, 20.0, Style::default());
    square(&mut ed, top, 10.0, 30.0, Style::default());
    fill(&mut ed, top, CYAN);
    (ed, top)
}

fn svg(ed: &Editor) -> String {
    String::from_utf8(to_svg_model(&prepare(ed.document(), false).model)).unwrap()
}

fn pdf(ed: &Editor) -> Vec<u8> {
    to_pdf_model(&prepare(ed.document(), false).model)
}

/// The colour at `(x, y)` mm of the PNG (1 mm margin); black where nothing
/// is painted.
fn pixel(ed: &Editor, x: f64, y: f64) -> [u8; 3] {
    let m = prepare(ed.document(), false).model;
    let png = to_png_model(&m, &PngOptions::default()).unwrap();
    let img = tiny_skia::Pixmap::decode_png(&png).unwrap();
    let (_, page) = m.page().unwrap();
    let k = f64::from(img.width()) / (page.width() + 2.0);
    let (px, py) = ((x - page.min.x + 1.0) * k, (page.max.y - y + 1.0) * k);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let p = img.pixel(px as u32, py as u32).unwrap().demultiply();
    [p.red(), p.green(), p.blue()]
}

fn at(text: &str, what: &str) -> usize {
    text.find(what)
        .unwrap_or_else(|| panic!("no {what} in {text}"))
}

/// The point on layer 1's right side that is inside the cyan square.
fn under(ed: &Editor) -> [u8; 3] {
    pixel(ed, 20.0, 13.0)
}

#[test]
fn a_cover_hides_the_line_below_and_keeps_its_own() {
    let (mut ed, top) = doc();
    let (plain_svg, plain_pdf) = (svg(&ed), pdf(&ed));
    assert_eq!(under(&ed), WHITE_PAGE, "the line shows through the fill");
    cover(&mut ed, top);
    assert_eq!(under(&ed), CYAN, "covered");
    assert_eq!(pixel(&ed, 10.0, 15.0), WHITE_PAGE, "its own outline");
    // SVG: layer 1's lines, then the cover's fill, then its lines.
    let s = svg(&ed);
    let low = at(&s, &format!("id=\"layer-{L1}\""));
    let fill = at(&s, "id=\"fills\"");
    let high = at(&s, &format!("id=\"layer-{top}\""));
    assert!(low < fill && fill < high, "{s}");
    assert_eq!(s.matches("<g").count(), s.matches("</g>").count());
    assert_ne!(pdf(&ed), plain_pdf);
    // Off again: exactly the files there were.
    set(
        &mut ed,
        top,
        LayerProps {
            cover_below: Some(false),
            ..Default::default()
        },
    );
    assert_eq!(svg(&ed), plain_svg);
    assert_eq!(pdf(&ed), plain_pdf);
}

/// A hidden layer that is exported still writes its own fill (#1064).
#[test]
fn a_hidden_or_unexported_cover_covers_nothing() {
    for (props, written) in [
        (
            LayerProps {
                visible: Some(false),
                ..Default::default()
            },
            true,
        ),
        (
            LayerProps {
                export_enabled: Some(false),
                ..Default::default()
            },
            false,
        ),
    ] {
        let (mut ed, top) = doc();
        cover(&mut ed, top);
        set(&mut ed, top, props);
        assert_eq!(under(&ed), WHITE_PAGE);
        assert_eq!(svg(&ed).contains("#00ffff"), written, "its own fill");
    }
}

/// A layer with no fill hides nothing, and changes no file.
#[test]
fn a_cover_without_a_fill_changes_nothing() {
    let (mut ed, top) = doc();
    let bare = layer(&mut ed, OperationKind::Draw);
    square(&mut ed, bare, 5.0, 25.0, Style::default());
    let before = (svg(&ed), pdf(&ed));
    cover(&mut ed, bare);
    assert_eq!((svg(&ed), pdf(&ed)), before);
    let _ = top;
}

/// Only the ticked layer covers: what is below it goes, what is above stays;
/// moving it in the layer order changes which is which.
#[test]
fn the_layer_order_decides_what_is_covered() {
    let (mut ed, middle) = doc();
    let upper = layer(&mut ed, OperationKind::Draw);
    square(&mut ed, upper, 15.0, 25.0, Style::default());
    cover(&mut ed, middle);
    assert_eq!(under(&ed), CYAN);
    assert_eq!(pixel(&ed, 15.0, 17.0), WHITE_PAGE, "the layer above");
    ed.apply(&Command::ReorderLayer {
        layer: middle,
        to: 0,
    })
    .unwrap();
    assert_eq!(under(&ed), WHITE_PAGE, "nothing is below it now");
}

/// A machine's lines are never covered, and keep their order among
/// themselves when a cover moves them up.
#[test]
fn machine_lines_stay_on_top_in_export_order() {
    let mut ed = Editor::new(Document::new());
    let kinds = [
        OperationKind::Engrave,
        OperationKind::Score,
        OperationKind::Cut,
    ];
    let machines: Vec<LayerId> = kinds.iter().map(|k| layer(&mut ed, *k)).collect();
    let top = layer(&mut ed, OperationKind::Draw);
    for (i, id) in machines.iter().enumerate() {
        let lo = i as f64;
        square(&mut ed, *id, lo, 20.0 - lo, Style::default());
    }
    square(&mut ed, top, 10.0, 30.0, Style::default());
    fill(&mut ed, top, CYAN);
    cover(&mut ed, top);
    let s = svg(&ed);
    let fills = at(&s, "id=\"fills\"");
    let order: Vec<usize> = machines
        .iter()
        .map(|id| at(&s, &format!("id=\"layer-{id}\"")))
        .collect();
    assert!(fills < order[0], "{s}");
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{s}");
    let p = String::from_utf8_lossy(&pdf(&ed)).into_owned();
    let drawn: Vec<usize> = (0..3)
        .map(|i| p.rfind(&format!("/OC /L{i} BDC")).unwrap())
        .collect();
    assert!(drawn.windows(2).all(|w| w[0] < w[1]), "{p}");
    assert_ne!(pixel(&ed, 20.0, 13.0), CYAN, "the engrave line");
}

/// Export checks say once that a machine draws covered lines too.
#[test]
fn the_checks_note_covered_lines_once() {
    let notes = |ed: &Editor| {
        let model = prepare(ed.document(), false).model;
        let report = validate(&model);
        report.of_kind(IssueKind::CoveredLines).count()
    };
    let (mut ed, top) = doc();
    assert_eq!(notes(&ed), 0);
    cover(&mut ed, top);
    assert_eq!(notes(&ed), 1);
    let upper = layer(&mut ed, OperationKind::Draw);
    square(&mut ed, upper, 15.0, 25.0, Style::default());
    fill(&mut ed, upper, [255, 0, 255]);
    cover(&mut ed, upper);
    assert_eq!(notes(&ed), 1, "no count: one note");
}

/// The cover may have no outline at all: its fill still goes out, and covers.
#[test]
fn a_cover_with_hidden_outlines_still_covers() {
    let mut ed = Editor::new(Document::new());
    let top = layer(&mut ed, OperationKind::Draw);
    square(&mut ed, L1, 0.0, 20.0, Style::default());
    let hidden = Style {
        stroke_off: true,
        ..Style::default()
    };
    square(&mut ed, top, 10.0, 30.0, hidden);
    fill(&mut ed, top, CYAN);
    cover(&mut ed, top);
    assert_eq!(under(&ed), CYAN);
    assert!(svg(&ed).contains("#00ffff"));
    let p = String::from_utf8_lossy(&pdf(&ed)).into_owned();
    assert!(p.contains("0 1 1 rg"), "{p}");
}
