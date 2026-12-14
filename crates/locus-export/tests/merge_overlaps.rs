// SPDX-License-Identifier: AGPL-3.0-or-later
//! #619: strokes of one path whose style changes along it are painted as
//! one below 100 % opacity, unless the document keeps their overlaps. A path
//! in one style, or at 100 %, is written as it always was.
#![allow(clippy::unwrap_used)]

use locus_doc::{
    BlendMode, Cap, Command, CutParams, Document, Editor, EntityId, Geom, Join, LayerProps,
    Operation, Stroke, Style,
};
use locus_export::profile::{MachineKind, presets};
use locus_export::{
    ExportModel, prepare, prepare_for, to_dxf_model, to_pdf_model, to_png_model, to_svg_model,
};
use locus_geom::Vec2;
use locus_stroke::{Dash, DashAlign};

const CAPS: [Cap; 3] = [Cap::Butt, Cap::Round, Cap::Square];
const JOINS: [Join; 3] = [Join::Round, Join::Bevel, Join::Miter { limit: 4.0 }];
/// 40 % once, and twice where two strokes overlap, of 255.
const ONCE: u8 = 102;
const TWICE: u8 = 163;

fn style(cap: Cap, join: Join, opacity: f64) -> Style {
    let mut s = Style {
        width: 6.0,
        opacity,
        stroke: Stroke::Colour([200, 0, 0]),
        ..Style::default()
    };
    (s.line.cap, s.line.join) = (cap, join);
    s
}

/// Lines end to end along a zigzag, one per style.
fn path(styles: &[Style]) -> (Editor, Vec<EntityId>) {
    let mut ed = Editor::new(Document::new());
    let mut add = |geom, style: Style| {
        ed.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style,
            geom,
        })
        .unwrap()
        .entities[0]
    };
    let pts: Vec<EntityId> = (0..=styles.len())
        .map(|i| {
            let pos = Vec2::new(i.div_ceil(2) as f64 * 20.0, (i / 2) as f64 * 20.0);
            add(Geom::Point { pos }, Style::default())
        })
        .collect();
    let ids = styles
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let (start, end) = (pts[i], pts[i + 1]);
            add(Geom::Line { start, end }, s.clone())
        })
        .collect();
    (ed, ids)
}

fn keep(ed: &mut Editor, on: bool) {
    ed.apply(&Command::SetKeepOverlaps { on }).unwrap();
}

fn model(ed: &Editor) -> ExportModel {
    prepare(ed.document(), false).model
}

fn svg(m: &ExportModel) -> String {
    String::from_utf8(to_svg_model(m)).unwrap()
}

/// The picture's alpha over 70 × 70 mm, 5 pixels a millimetre.
fn alpha(m: &ExportModel) -> Vec<u8> {
    let (lo, hi) = (Vec2::new(-15.0, -15.0), Vec2::new(55.0, 55.0));
    let px = locus_export::png::view(m, lo, hi, (350, 350), true).unwrap();
    px.chunks(4).map(|p| p[3]).collect()
}

#[test]
fn every_cap_and_join_is_even_when_merged_and_darker_when_kept() {
    for cap in CAPS {
        for join in JOINS {
            // A second style that always differs.
            let other = if cap == Cap::Round {
                Cap::Square
            } else {
                Cap::Round
            };
            let (mut ed, _) = path(&[style(cap, join, 0.4), style(other, join, 0.4)]);
            let merged = alpha(&model(&ed));
            let at = |a: &[u8], v| a.iter().filter(|p| **p == v).count();
            let top = merged.iter().max().copied();
            assert_eq!(top, Some(ONCE), "{cap:?} {join:?}");
            keep(&mut ed, true);
            let kept = alpha(&model(&ed));
            assert!(at(&kept, TWICE) > 100, "{cap:?} {join:?}");
            // Nothing else moves: the same places are painted.
            for (i, (m, k)) in merged.iter().zip(&kept).enumerate() {
                assert_eq!(*m == 0, *k == 0, "{cap:?} {join:?} pixel {i}");
                if *k == ONCE || *k == TWICE {
                    assert_eq!(*m, ONCE, "{cap:?} {join:?} pixel {i}");
                }
            }
        }
    }
}

#[test]
fn svg_and_pdf_fade_the_strokes_together() {
    let round = style(Cap::Round, Join::Round, 0.4);
    let (mut ed, _) = path(&[round.clone(), style(Cap::Square, Join::Round, 0.4)]);
    let s = svg(&model(&ed));
    assert_eq!(s.matches("opacity=").count(), 1, "{s}");
    let group = s.split("<g opacity=\"0.4\">").nth(1).unwrap();
    let group = group.split("</g>").next().unwrap();
    assert_eq!(group.matches("<path").count(), 2, "{s}");
    let pdf = String::from_utf8_lossy(&to_pdf_model(&model(&ed))).into_owned();
    assert_eq!(pdf.matches("/S /Transparency").count(), 1, "{pdf}");
    assert!(pdf.contains("/BM /Normal /CA 0.4 /ca 0.4"), "{pdf}");
    let form = pdf.split("/Subtype /Form").nth(1).unwrap();
    let form = form.split("endstream").next().unwrap();
    assert_eq!(form.matches("\nS\n").count(), 2, "both strokes: {form}");
    assert!(!form.contains(" gs"), "opaque inside: {form}");

    keep(&mut ed, true);
    let s = svg(&model(&ed));
    assert_eq!(s.matches("opacity=\"0.4\"").count(), 2, "{s}");
    assert!(!s.contains("<g opacity"), "{s}");
    let pdf = to_pdf_model(&model(&ed));
    assert!(!String::from_utf8_lossy(&pdf).contains("/Transparency"));
}

/// What was right already doesn't change: the setting makes no difference,
/// byte for byte, to a path in one style, one at 100 %, strokes of two
/// colours or that don't touch, or a lone stroke.
#[test]
fn one_style_and_full_opacity_are_written_as_before() {
    let a = |o| style(Cap::Round, Join::Round, o);
    let b = |o| style(Cap::Square, Join::Round, o);
    let blue = Style {
        stroke: Stroke::Colour([0, 0, 200]),
        ..b(0.4)
    };
    let cases = [
        ("one style", vec![a(0.4), a(0.4), a(0.4)]),
        ("full opacity", vec![a(1.0), b(1.0), a(1.0)]),
        ("two colours", vec![a(0.4), blue]),
        ("two opacities", vec![a(0.4), b(0.5)]),
        ("one stroke", vec![a(0.4)]),
    ];
    for (what, styles) in cases {
        let (mut ed, _) = path(&styles);
        let files = |ed: &Editor| {
            let m = model(ed);
            assert!(m.layers.iter().all(|l| l.merged.is_empty()), "{what}");
            let png = to_png_model(&m, &Default::default()).unwrap();
            (to_svg_model(&m), to_pdf_model(&m), png)
        };
        let merging = files(&ed);
        assert!(!String::from_utf8_lossy(&merging.1).contains("/Transparency"));
        keep(&mut ed, true);
        assert!(merging == files(&ed), "{what}");
    }
}

/// Machines read paths, not paint: cut layers, DXF and a pen plotter's job
/// are the same either way.
#[test]
fn machine_jobs_are_the_same_either_way() {
    let (mut ed, _) = path(&[
        style(Cap::Round, Join::Round, 0.4),
        style(Cap::Square, Join::Round, 0.4),
        style(Cap::Round, Join::Round, 0.4),
    ]);
    let mut plotter = presets().remove(0);
    plotter.machine = MachineKind::Plotter;
    let jobs = |ed: &Editor| {
        let mut m = prepare_for(ed.document(), false, Some(&plotter)).model;
        assert!(m.layers.iter().all(|l| l.merged.is_empty()));
        m.layers.iter_mut().for_each(|l| l.styles.clear());
        (to_dxf_model(&model(ed)), m)
    };
    let before = jobs(&ed);
    keep(&mut ed, true);
    assert!(before == jobs(&ed));
    keep(&mut ed, false);
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props: LayerProps {
            operation: Some(Operation::Cut(CutParams::default())),
            ..LayerProps::default()
        },
    })
    .unwrap();
    let cut = svg(&model(&ed));
    assert!(!cut.contains("opacity"), "{cut}");
    keep(&mut ed, true);
    assert_eq!(svg(&model(&ed)), cut);
}

/// Corner-aligned dashes, a dash per path, and extra strokes are part of
/// their stroke, so of its group.
#[test]
fn dashes_and_extra_strokes_merge_too() {
    let mut dashed = style(Cap::Square, Join::Round, 0.4);
    dashed.line.dash = Dash::new(&[5.0, 8.0], 0.0, DashAlign::Corners).ok();
    assert!(dashed.line.dash.is_some());
    let mut extra = style(Cap::Round, Join::Round, 0.4);
    extra.line.extra = vec![locus_stroke::StrokeLayer {
        offset: 2.0,
        width: 3.0,
        colour: None,
        pen: None,
        dash: None,
        cap: None,
    }];
    let (ed, _) = path(&[extra, dashed]);
    assert_eq!(alpha(&model(&ed)).iter().max(), Some(&ONCE));
    assert_eq!(svg(&model(&ed)).matches("<g opacity").count(), 1);
}

/// A merged path on a blended layer: a group in the layer's group, which
/// the PDF's forms can find.
#[test]
fn a_blended_layer_merges_inside_its_own_group() {
    let (mut ed, _) = path(&[
        style(Cap::Round, Join::Round, 0.5),
        style(Cap::Square, Join::Round, 0.5),
    ]);
    ed.apply(&Command::SetLayerBlend {
        id: Document::default_layer(),
        blend: BlendMode::Multiply,
        opacity: 0.5,
    })
    .unwrap();
    let m = model(&ed);
    let top = alpha(&m).into_iter().max().unwrap();
    assert!((63..=65).contains(&top), "a quarter, once: {top}");
    let pdf = String::from_utf8_lossy(&to_pdf_model(&m)).into_owned();
    assert_eq!(pdf.matches("/S /Transparency").count(), 2);
    let shared = pdf
        .split("endobj")
        .find(|o| o.contains("<< /ExtGState") && !o.contains("/Type /Page"))
        .unwrap();
    assert!(shared.contains("/XObject << /Fm0"), "{shared}");
}

/// Exporting a selection: one stroke of the group is a plain path again.
#[test]
fn a_stroke_exported_alone_is_a_plain_path() {
    let (ed, ids) = path(&[
        style(Cap::Round, Join::Round, 0.4),
        style(Cap::Square, Join::Round, 0.4),
    ]);
    let s = svg(&model(&ed).only(&[ids[0]].into()));
    assert!(!s.contains("<g opacity"), "{s}");
    assert_eq!(s.matches("opacity=\"0.4\"").count(), 1, "{s}");
}
