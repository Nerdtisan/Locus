// SPDX-License-Identifier: AGPL-3.0-or-later
//! #1043: halftone fills in the files (SPEC §6.3, §8).
#![allow(clippy::unwrap_used)]

use locus_doc::halftone::{Halftone, Tone};
use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, Editor, Geom, LayerProps, Operation, OperationKind};
use locus_export::{
    IssueKind, LeaveOut, PngOptions, collect, prepare_export, to_pdf_model,
    to_pdf_model_compressed, to_png_model, to_svg_model,
};
use locus_geom::Vec2;

fn halftone(spacing: f64) -> RegionFill {
    RegionFill {
        halftone: Some(Box::new(Halftone {
            tone: Tone::Even,
            angle: 0.0,
            spacing,
            smallest: 0.0,
            largest: spacing / 2.0,
            ..Halftone::default()
        })),
        ..RegionFill::colour([200, 0, 0])
    }
}

fn add(ed: &mut Editor, geom: Geom) -> locus_doc::EntityId {
    ed.apply(&Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        style: Default::default(),
        geom,
    })
    .unwrap()
    .entities[0]
}

/// A circle of radius `r` about `at`, filled with `fill`.
fn circle(r: f64, at: Vec2, fill: RegionFill) -> Editor {
    let mut ed = Editor::new(Document::new());
    let center = add(&mut ed, Geom::Point { pos: at });
    add(&mut ed, Geom::Circle { center, radius: r });
    let regions = locus_doc::regions::regions(ed.document())
        .iter()
        .map(|r| r.key.clone())
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(fill),
    })
    .unwrap();
    ed
}

fn set_operation(ed: &mut Editor, op: Operation) {
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props: LayerProps {
            operation: Some(op),
            ..Default::default()
        },
    })
    .unwrap();
}

fn for_machine(ed: &Editor, id: &str) -> locus_export::Prepared {
    let p = locus_export::profile::find(id, &[]).unwrap();
    locus_export::prepare_for(ed.document(), false, Some(&p))
}

/// #1078: a machine whose file keeps colours keeps halftones, the same dots
/// as with no machine.
#[test]
fn a_cutters_and_a_lasers_svg_have_the_dots() {
    let ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(2.0));
    let plain = locus_export::prepare_for(ed.document(), false, None).model;
    for id in ["cricut", "lightburn", "silhouette-designer-plus"] {
        let made = for_machine(&ed, id);
        assert_eq!(made.model.fills, plain.fills, "{id}");
        assert!(made.model.halftones_dropped.is_empty(), "{id}");
        assert!(text(to_svg_model(&made.model)).contains("#c80000"), "{id}");
    }
}

#[test]
fn the_cricut_halftone_matches_its_golden() {
    let ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(4.0));
    let got = text(to_svg_model(&for_machine(&ed, "cricut").model)).replace("\r\n", "\n");
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cricut_halftone.svg");
    if std::env::var_os("LOCUS_UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(got, want);
}

/// A format of lines only still says it can't have them.
#[test]
fn a_cutters_dxf_leaves_the_dots_out_and_says_so() {
    let ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(2.0));
    let made = for_machine(&ed, "silhouette-basic-12");
    assert_eq!(made.model.lost_halftones("dxf", None).len(), 1);
    assert!(made.model.fills.iter().all(|f| f.halftone.is_none()));
}

/// With its outline switched off, a halftone's dots still go out.
#[test]
fn a_halftone_with_no_stroke_still_goes_to_a_cutter() {
    let mut ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(2.0));
    let ids: Vec<_> = ed.document().entities().iter().map(|(id, _)| id).collect();
    ed.apply(&Command::SetStyle {
        entities: ids,
        patch: locus_doc::StylePatch {
            stroke_on: Some(false),
            ..Default::default()
        },
    })
    .unwrap();
    let made = for_machine(&ed, "cricut");
    assert!(
        made.model
            .fills
            .iter()
            .any(|f| !f.filled_paths().is_empty())
    );
    let said: Vec<_> = made.report.issues.iter().map(|i| &i.message).collect();
    assert!(!said.iter().any(|m| m.contains("othing")), "{said:?}");
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
fn svg_and_pdf_write_the_dots_as_one_path_of_real_shapes() {
    let ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(2.0));
    let model = collect(ed.document());
    let dots = model.fills[0].halftone.as_ref().unwrap();
    assert!(dots.len() > 60, "{}", dots.len());
    let svg = text(to_svg_model(&model));
    let fills = svg.split("id=\"fills\"").nth(1).unwrap();
    let group = fills.split("</g>").next().unwrap();
    assert_eq!(group.matches("<path").count(), 1, "{group}");
    assert_eq!(group.matches('Z').count(), dots.len());
    assert!(group.contains('A') && !svg.contains("clipPath"), "{group}");
    let pdf = text(to_pdf_model(&model));
    assert_eq!(pdf.matches("\nf*\n").count(), 1);
    assert!(!pdf.contains("W* n\n/") && pdf.matches("h\n").count() > 60);
}

#[test]
fn png_paints_the_dots_and_leaves_the_gaps() {
    let ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(4.0));
    let png = to_png_model(&collect(ed.document()), &PngOptions::default()).unwrap();
    let solid = circle(10.0, Vec2::new(0.0, 0.0), RegionFill::colour([200, 0, 0]));
    let full = to_png_model(&collect(solid.document()), &PngOptions::default()).unwrap();
    let red = |png: &[u8]| {
        let map = tiny_skia::Pixmap::decode_png(png).unwrap();
        map.pixels()
            .iter()
            .filter(|p| p.alpha() > 200 && p.red() > 150 && p.green() < 60)
            .count() as f64
    };
    // Dots half the spacing across cover about a fifth (π/16).
    let share = red(&png) / red(&full);
    assert!((0.12..0.28).contains(&share), "{share}");
}

#[test]
fn a_moved_drawing_keeps_its_dots() {
    let at = |p: Vec2| {
        let ed = circle(10.0, p, halftone(2.0));
        collect(ed.document()).fills[0]
            .halftone
            .as_ref()
            .unwrap()
            .len()
    };
    assert_eq!(at(Vec2::new(0.0, 0.0)), at(Vec2::new(37.13, -8.77)));
    let ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(2.0));
    let mut model = collect(ed.document());
    let before = model.fills[0].halftone.as_ref().unwrap()[0].start();
    model.translate(Vec2::new(5.0, 3.0));
    let after = model.fills[0].halftone.as_ref().unwrap()[0].start();
    assert!(after.distance(before + Vec2::new(5.0, 3.0)) < 1e-9);
}

#[test]
fn a_file_that_cannot_have_a_halftone_says_so_and_never_fills_it() {
    let ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(2.0));
    let model = collect(ed.document());
    let lost = |m: &locus_export::ExportModel, f: &str| -> usize {
        m.lost_halftones(f, None).iter().map(|x| x.1).sum()
    };
    assert_eq!(lost(&model, "svg"), 0);
    assert_eq!(lost(&model, "dxf"), 1);
    // Every built-in machine profile.
    for profile in locus_export::profile::presets() {
        let prepared = prepare_export(
            ed.document(),
            false,
            Some(&profile),
            Default::default(),
            LeaveOut::AtTheEdge,
        );
        // A pen plotter draws the dots (#1043).
        let drawn = profile.plot_pen().is_some();
        // A file that keeps colours has them (#1078).
        if !drawn && profile.keeps_fills() {
            assert_eq!(lost(&prepared.model, "svg"), 0, "{}", profile.id);
            assert!(
                text(to_svg_model(&prepared.model)).contains("#c80000"),
                "{}",
                profile.id
            );
        } else {
            assert!(prepared.model.fills.is_empty(), "{}", profile.id);
            assert_eq!(
                lost(&prepared.model, "svg"),
                usize::from(!drawn),
                "{}",
                profile.id
            );
            // Where they are drawn, it is in the fill's colour.
            let coloured = text(to_svg_model(&prepared.model)).contains("#c80000");
            assert_eq!(coloured, drawn, "{}", profile.id);
        }
    }
    // A machine layer loses it as it does a colour.
    for kind in OperationKind::ALL {
        if kind == OperationKind::Draw {
            continue;
        }
        let mut ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(2.0));
        set_operation(&mut ed, kind.default_operation());
        let model = collect(ed.document());
        assert!(model.fills.is_empty(), "{kind:?}");
        // An Engrave layer engraves the dots (#1043).
        if !matches!(kind, OperationKind::Reference | OperationKind::Engrave) {
            assert_eq!(model.lost_fills(None).len(), 1, "{kind:?}");
        }
    }
}

#[test]
fn too_many_dots_are_reported_with_the_spacing_that_fits() {
    let ed = circle(400.0, Vec2::new(0.0, 0.0), halftone(1.0));
    let prepared = prepare_export(
        ed.document(),
        false,
        None,
        Default::default(),
        LeaveOut::AtTheEdge,
    );
    assert!(
        prepared.model.fills[0]
            .halftone
            .as_ref()
            .unwrap()
            .is_empty()
    );
    let issue = prepared
        .report
        .issues
        .iter()
        .find(|i| i.kind == IssueKind::HalftoneDots)
        .unwrap();
    assert!(issue.message.contains("spacing of"), "{}", issue.message);
    // Never the whole region in its colour.
    assert!(!text(to_svg_model(&prepared.model)).contains("#c80000"));
}

/// The stream of each object of a PDF, inflated where it is compressed.
fn streams(file: &[u8]) -> Vec<Vec<u8>> {
    let mark = b"/Length ";
    let mut out = Vec::new();
    let mut rest = file;
    while let Some(at) = rest.windows(mark.len()).position(|w| w == mark) {
        let dict = &rest[..at];
        rest = &rest[at + mark.len()..];
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let length: usize = std::str::from_utf8(&rest[..digits])
            .unwrap()
            .parse()
            .unwrap();
        let data = &rest[digits..].strip_prefix(b" >>\nstream\n").unwrap()[..length];
        out.push(if dict.ends_with(b"/Filter /FlateDecode ") {
            miniz_oxide::inflate::decompress_to_vec_zlib(data).unwrap()
        } else {
            data.to_vec()
        });
    }
    out
}

/// #1043, #1045: compressing changes nothing of the dots.
#[test]
fn a_compressed_pdf_inflates_to_the_same_dots() {
    let ed = circle(10.0, Vec2::new(0.0, 0.0), halftone(2.0));
    let model = collect(ed.document());
    let plain = to_pdf_model(&model);
    let small = to_pdf_model_compressed(&model);
    assert!(small.len() < plain.len());
    assert_eq!(streams(&small), streams(&plain));
    assert!(
        streams(&small)
            .iter()
            .any(|s| text(s.clone()).contains("\nf*\n"))
    );
}

/// Timings on a whole drawing for #1055: `cargo test --release -p
/// locus-export huge_net_drawing -- --ignored --nocapture`.
#[test]
#[ignore = "timing, run by hand"]
fn huge_net_drawing_timings() {
    use std::time::Instant;
    let mut ed = Editor::new(Document::new());
    let start = Instant::now();
    let rect = |ed: &mut Editor, x: f64, y: f64, side: f64| {
        let corners = [(0.0, 0.0), (side, 0.0), (side, side), (0.0, side)];
        let points = corners.map(|(u, v)| {
            let pos = Vec2::new(x + u, y + v);
            add(ed, Geom::Point { pos })
        });
        for i in 0..4 {
            let (start, end) = (points[i], points[(i + 1) % 4]);
            add(ed, Geom::Line { start, end });
        }
    };
    rect(&mut ed, 0.0, 0.0, 1803.0);
    for i in 0..36 {
        for j in 0..36 {
            rect(
                &mut ed,
                f64::from(i) * 50.0 + 3.0,
                f64::from(j) * 50.0 + 3.0,
                47.0,
            );
        }
    }
    println!("built: {:?}", start.elapsed());
    let regions = locus_doc::regions::regions(ed.document());
    let net = regions.iter().max_by_key(|r| r.holes.len()).unwrap();
    assert_eq!(net.holes.len(), 36 * 36);
    let frame = locus_doc::gradient::region_frame_at(net, 0.0, false).unwrap();
    let loops = std::iter::once(&net.outer)
        .chain(&net.holes)
        .cloned()
        .collect();
    let area = locus_region::Area { loops };
    let key = net.key.clone();
    drop(regions);
    let click = || {
        let start = Instant::now();
        let h = locus_export::halftone::fitting(&area, &Halftone::default(), &frame);
        let fitted = start.elapsed();
        let made = locus_export::halftone::dots(&area, &h, &frame).map(|d| d.count);
        println!(
            "  fit {fitted:?}, whole click {:?}, {made:?}",
            start.elapsed()
        );
        h
    };
    println!("click, preview off:");
    let h = click();
    ed.apply(&Command::SetRegionFill {
        regions: vec![key],
        fill: Some(RegionFill {
            halftone: Some(Box::new(h)),
            ..RegionFill::colour([0, 0, 0])
        }),
    })
    .unwrap();
    let doc = ed.document();
    let export = || {
        let start = Instant::now();
        let model = locus_export::prepare(doc, false).model;
        let prepared = start.elapsed();
        let bytes = to_svg_model(&model).len();
        println!(
            "  prepare {prepared:?}, with SVG {:?}, {bytes} bytes",
            start.elapsed()
        );
    };
    println!("export, or the preview's work:");
    export();
    println!("click, preview at work beside it:");
    std::thread::scope(|s| {
        s.spawn(export);
        click();
    });
}
