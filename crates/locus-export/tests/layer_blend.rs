// SPDX-License-Identifier: AGPL-3.0-or-later
//! Layer blending, opacity, cutting and knockouts in export (#459).
#![allow(clippy::unwrap_used)]

use locus_doc::region_fill::RegionFill;
use locus_doc::{
    BlendMode, Command, Document, Editor, EngraveMode, EngraveParams, Geom, LayerId, LayerProps,
    Operation, RegionLinks,
};
use locus_export::{
    ExportModel, PngOptions, Shape, prepare, to_pdf_model, to_png_model, to_svg_model,
};
use locus_geom::Vec2;

const L1: LayerId = Document::default_layer();

fn square(ed: &mut Editor, layer: LayerId, lo: f64, hi: f64) {
    let mut add = |geom| {
        ed.apply(&Command::AddEntity {
            layer,
            construction: false,
            geom,
            style: Default::default(),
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

/// A yellow 20 × 20 square on layer 1, and a cyan one shifted by (10, 10)
/// on a second layer over it.
fn doc() -> (Editor, LayerId) {
    let mut ed = Editor::new(Document::new());
    let l2 = ed
        .apply(&Command::AddLayer {
            name: "Two".to_owned(),
            colour: [0, 0, 0],
            operation: Operation::Draw,
        })
        .unwrap()
        .layers[0];
    square(&mut ed, L1, 0.0, 20.0);
    square(&mut ed, l2, 10.0, 30.0);
    for (layer, c) in [(L1, [255, 255, 0]), (l2, [0, 255, 255])] {
        let regions = locus_doc::regions::regions(ed.document())
            .into_iter()
            .filter(|r| locus_doc::regions::layer_of(ed.document(), r) == Some(layer))
            .map(|r| r.key)
            .collect();
        ed.apply(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill::colour(c)),
        })
        .unwrap();
    }
    (ed, l2)
}

fn blend(ed: &mut Editor, id: LayerId, blend: BlendMode, opacity: f64) {
    ed.apply(&Command::SetLayerBlend { id, blend, opacity })
        .unwrap();
}

fn model(ed: &Editor) -> ExportModel {
    prepare(ed.document(), false).model
}

/// The pixel at `(x, y)` mm of the PNG, whose page has a 1 mm margin.
fn pixel(m: &ExportModel, x: f64, y: f64) -> [u8; 3] {
    let png = to_png_model(m, &PngOptions::default()).unwrap();
    let img = tiny_skia::Pixmap::decode_png(&png).unwrap();
    let (_, page) = m.page().unwrap();
    let k = f64::from(img.width()) / (page.width() + 2.0);
    let (px, py) = ((x - page.min.x + 1.0) * k, (page.max.y - y + 1.0) * k);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let p = img.pixel(px as u32, py as u32).unwrap().demultiply();
    [p.red(), p.green(), p.blue()]
}

#[test]
fn nothing_is_written_at_the_defaults() {
    let (ed, _) = doc();
    let m = model(&ed);
    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    assert!(!svg.contains("mix-blend-mode"));
    let pdf = String::from_utf8_lossy(&to_pdf_model(&m)).into_owned();
    assert!(!pdf.contains("/BM"));
    assert_eq!(pixel(&m, 15.0, 15.0), [0, 255, 255], "the upper one");
}

/// Yellow × cyan = green in the PNG; the mode and opacity in SVG and PDF.
#[test]
fn a_blended_layer_combines_with_what_is_under_it() {
    let (mut ed, l2) = doc();
    blend(&mut ed, l2, BlendMode::Multiply, 1.0);
    let m = model(&ed);
    assert_eq!(pixel(&m, 15.0, 15.0), [0, 255, 0]);
    assert_eq!(pixel(&m, 25.0, 25.0), [0, 255, 255]);
    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    // Its fills and its strokes.
    assert_eq!(svg.matches("mix-blend-mode:multiply").count(), 2, "{svg}");
    assert_eq!(svg.matches("<g").count(), svg.matches("</g>").count());
    let pdf = String::from_utf8_lossy(&to_pdf_model(&m)).into_owned();
    assert_eq!(pdf.matches("/BM /Multiply").count(), 2);
    assert_eq!(pdf.matches(" Do Q").count(), 2);
    blend(&mut ed, l2, BlendMode::Normal, 0.5);
    let m = model(&ed);
    let [r, g, b] = pixel(&m, 15.0, 15.0);
    assert!((125..=130).contains(&r) && g == 255 && (125..=130).contains(&b));
    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    assert_eq!(svg.matches(" opacity=\"0.5\"").count(), 2, "{svg}");
}

/// Every object a PDF refers to is there (the groups are numbered last).
#[test]
fn pdf_references_resolve() {
    let (mut ed, l2) = doc();
    blend(&mut ed, l2, BlendMode::Screen, 0.4);
    blend(&mut ed, L1, BlendMode::Difference, 1.0);
    let pdf = String::from_utf8_lossy(&to_pdf_model(&model(&ed))).into_owned();
    let objects = pdf.matches(" 0 obj").count();
    // (Not the "0 0 0 RG" of a black stroke.)
    for w in pdf.replace(" RG", "").split(" 0 R") {
        let n = w.rsplit(|c: char| !c.is_ascii_digit()).next().unwrap();
        if let Ok(n) = n.parse::<usize>() {
            assert!((1..=objects).contains(&n), "{n} of {objects}");
        }
    }
}

/// Blending never reaches a machine layer.
#[test]
fn machine_layers_ignore_blending() {
    let (mut ed, l2) = doc();
    ed.apply(&Command::SetLayerProps {
        id: l2,
        props: LayerProps {
            operation: Some(Operation::Score),
            ..LayerProps::default()
        },
    })
    .unwrap();
    let before = to_svg_model(&model(&ed));
    blend(&mut ed, l2, BlendMode::Multiply, 0.3);
    assert_eq!(to_svg_model(&model(&ed)), before);
}

/// #597: with both layers filled, Cut by writes the pieces and Knock out by
/// the hole, each under the other layer's own fill; with only one filled
/// too, and nothing when the linked layer is hidden or apart.
#[test]
fn links_work_whichever_layers_are_filled() {
    let paths = |m: &ExportModel, l: LayerId| -> Vec<usize> {
        let fills = m.fills.iter().filter(|f| f.layer == l);
        let mut v: Vec<usize> = fills
            .flat_map(|f| f.paths.iter().map(|p| p.segs.len()))
            .collect();
        v.sort_unstable();
        v
    };
    for both in [true, false] {
        for (cut, knock) in [(true, false), (false, true)] {
            let (mut ed, l2) = doc();
            if !both {
                let keys: Vec<_> = locus_doc::regions::regions(ed.document())
                    .into_iter()
                    .filter(|r| locus_doc::regions::layer_of(ed.document(), r) == Some(l2))
                    .map(|r| r.key)
                    .collect();
                ed.apply(&Command::SetRegionFill {
                    regions: keys,
                    fill: None,
                })
                .unwrap();
            }
            let one = |on: bool| if on { vec![l2] } else { Vec::new() };
            ed.apply(&Command::SetLayerRegions {
                id: L1,
                links: RegionLinks {
                    cut_by: one(cut),
                    knockout_by: one(knock),
                },
            })
            .unwrap();
            let m = model(&ed);
            // The L and, when only cut, the corner piece.
            let want: &[usize] = if cut { &[4, 6] } else { &[6] };
            assert_eq!(paths(&m, L1), want, "{both} {cut}");
            let own: &[usize] = if both { &[4] } else { &[] };
            assert_eq!(paths(&m, l2), own, "the linked layer is unchanged");
            ed.apply(&Command::SetLayerProps {
                id: l2,
                props: LayerProps {
                    visible: Some(false),
                    ..LayerProps::default()
                },
            })
            .unwrap();
            assert_eq!(paths(&model(&ed), L1), [4], "hidden: no effect");
        }
    }
}

#[test]
fn knockouts_shape_fills_and_engraving() {
    let (mut ed, l2) = doc();
    let links = RegionLinks {
        cut_by: Vec::new(),
        knockout_by: vec![l2],
    };
    ed.apply(&Command::SetLayerRegions { id: L1, links })
        .unwrap();
    let m = model(&ed);
    let f = m.fills.iter().find(|f| f.layer == L1).unwrap();
    assert_eq!(f.paths.len(), 1);
    assert_eq!(f.paths[0].segs.len(), 6, "an L shape");
    // Engrave: the hatch leaves the corner out, in every filling mode.
    let hatch = |ed: &mut Editor, mode| {
        ed.apply(&Command::SetLayerProps {
            id: L1,
            props: LayerProps {
                operation: Some(Operation::Engrave(EngraveParams {
                    mode,
                    hatch_spacing: 1.0,
                    hatch_angle: 0.0,
                    ..EngraveParams::default()
                })),
                ..LayerProps::default()
            },
        })
        .unwrap();
        let m = model(ed);
        m.layers.into_iter().find(|l| l.id == L1).unwrap().paths
    };
    let lines = hatch(&mut ed, EngraveMode::Fill);
    assert!(lines.len() > 15);
    for p in &lines {
        let Shape::Line(l) = p.segs[0].shape else {
            panic!("a hatch line")
        };
        assert!(
            l.a.y < 10.0 + 1e-6 || l.a.x.max(l.b.x) <= 10.0 + 1e-6,
            "{l:?} is knocked out"
        );
    }
    for p in hatch(&mut ed, EngraveMode::OffsetFill) {
        for s in &p.segs {
            let b = s.shape.bbox();
            let c = b.min.lerp(b.max, 0.5);
            assert!(c.x < 10.0 || c.y < 10.0, "{c:?}");
        }
    }
}
