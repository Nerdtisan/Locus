// SPDX-License-Identifier: AGPL-3.0-or-later

//! Gradient fills in export (#436, ADR 0019 decision 4): SVG writes a
//! native linear or radial gradient in the region's frame (conic as clipped
//! bands), PDF writes native axial/radial shading clipped to the region
//! (#513; conic as bands), and PNG paints each pixel
//! from the same sampler as the canvas.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::gradient::{Gradient, GradientKind, Stop};
use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, Editor, Fill, Geom, Style};
use locus_export::{PngOptions, prepare, to_pdf_model, to_png_model, to_svg_model};
use locus_geom::Vec2;

/// A 40 × 20 mm rectangle on the default (Draw) layer, filled with `g`.
fn doc(g: Gradient) -> Document {
    sized_doc(g, 40.0, 20.0)
}

/// A `w` × `h` mm rectangle on the default (Draw) layer, filled with `g`.
fn sized_doc(g: Gradient, w: f64, h: f64) -> Document {
    let mut ed = Editor::new(Document::new());
    let l = Document::default_layer();
    let p: Vec<_> = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)]
        .iter()
        .map(|(x, y)| {
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                geom: Geom::Point {
                    pos: Vec2::new(*x, *y),
                },
                style: Style::default(),
            })
            .unwrap()
            .entities[0]
        })
        .collect();
    let mut lines = Vec::new();
    for k in 0..4 {
        lines.push(
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                geom: Geom::Line {
                    start: p[k],
                    end: p[(k + 1) % 4],
                },
                style: Style::default(),
            })
            .unwrap()
            .entities[0],
        );
    }
    let key = locus_doc::regions::regions(ed.document())[0].key.clone();
    ed.apply(&Command::SetRegionFill {
        regions: vec![key],
        fill: Some(RegionFill {
            fill: Fill::Colour([0, 0, 255]),
            opacity: 1.0,
            gradient: Some(Box::new(g)),
            halftone: None,
        }),
    })
    .unwrap();
    ed.into_document()
}

fn blue_to_white() -> Gradient {
    Gradient::linear_from([0, 0, 255])
}

#[test]
fn svg_writes_a_native_gradient_in_the_regions_frame() {
    let model = prepare(&doc(blue_to_white()), false).model;
    let svg = String::from_utf8(to_svg_model(&model)).unwrap();
    assert!(svg.contains("<linearGradient id=\"grad0\""), "{svg}");
    assert!(svg.contains("gradientUnits=\"userSpaceOnUse\""));
    assert!(svg.contains("stop-color=\"#0000ff\""));
    assert!(svg.contains("fill=\"url(#grad0)\""));
    let mut radial = blue_to_white();
    radial.kind = GradientKind::Elliptical { ratio: 0.5 };
    let svg = String::from_utf8(to_svg_model(&prepare(&doc(radial), false).model)).unwrap();
    assert!(svg.contains("<radialGradient"), "{svg}");
    assert!(svg.contains("scale(1 0.5)"));
    let mut conic = blue_to_white();
    conic.kind = GradientKind::Conic;
    let svg = String::from_utf8(to_svg_model(&prepare(&doc(conic), false).model)).unwrap();
    assert!(svg.contains("<clipPath"), "{svg}");
    assert_eq!(
        svg.matches("<polygon").count(),
        locus_export::gradient::BANDS
    );
}

/// The PDF's text (its content stream is not compressed).
fn pdf_text(g: Gradient) -> String {
    String::from_utf8_lossy(&to_pdf_model(&prepare(&doc(g), false).model)).into_owned()
}

/// #513: linear and radial gradients are native smooth shadings clipped to
/// the region, not bands; more than two stops stitch; stop opacity is a
/// soft mask; conic stays bands (PDF has no conic shading).
#[test]
fn pdf_writes_native_smooth_shading() {
    // Two stops: one axial shading with an exponential function.
    let t = pdf_text(blue_to_white());
    assert!(t.contains("W* n"), "the region clips it");
    assert!(t.contains("/ShadingType 2"), "{t}");
    assert!(t.contains("/Sh0 sh"));
    assert!(t.contains("/Shading << /Sh0 "));
    assert!(t.contains("/FunctionType 2 /Domain [0 1] /C0 [0 0 1] /C1 [1 1 1] /N 1"));
    assert!(!t.contains("/FunctionType 3"));
    assert!(!t.contains("/SMask"), "opaque stops need no mask");
    assert!(
        t.matches(" rg").count() < 4,
        "no bands: {} fills",
        t.matches(" rg").count()
    );
    // Four stops: a stitching function over three pieces.
    let mut four = blue_to_white();
    four.stops = vec![
        Stop {
            pos: 0.0,
            colour: [255, 0, 0],
            opacity: 1.0,
        },
        Stop {
            pos: 0.25,
            colour: [0, 255, 0],
            opacity: 1.0,
        },
        Stop {
            pos: 0.75,
            colour: [0, 0, 255],
            opacity: 1.0,
        },
        Stop {
            pos: 1.0,
            colour: [255, 255, 255],
            opacity: 1.0,
        },
    ];
    let t = pdf_text(four.clone());
    assert!(t.contains("/FunctionType 3 /Domain [0 1]"), "{t}");
    assert!(t.contains("/Bounds [0.25 0.75]"));
    assert!(t.contains("/Encode [0 1 0 1 0 1]"));
    // Elliptical: a radial shading, squashed by its cm.
    let mut ell = blue_to_white();
    ell.kind = GradientKind::Elliptical { ratio: 0.5 };
    let t = pdf_text(ell);
    assert!(t.contains("/ShadingType 3 /Coords [0 0 0 0 0 "), "{t}");
    // Stop opacity: a luminosity soft mask from a grey copy.
    let mut fade = four;
    fade.stops[3].opacity = 0.0;
    let t = pdf_text(fade);
    assert!(t.contains("/SMask << /Type /Mask /S /Luminosity"), "{t}");
    assert!(t.contains("/ColorSpace /DeviceGray"));
    assert!(t.contains("/SM0 gs"));
    // Conic: clipped bands still.
    let mut conic = blue_to_white();
    conic.kind = GradientKind::Conic;
    let t = pdf_text(conic);
    assert!(!t.contains("/ShadingType"));
    assert!(t.matches(" rg").count() >= locus_export::gradient::BANDS);
}

/// Rotate with shape (#513): the shading follows the region's frame, so a
/// turned frame changes the matrix the shading is drawn with.
#[test]
fn pdf_shading_follows_the_frame() {
    let cm = |t: &str| {
        t.lines()
            .find(|l| l.ends_with(" cm /Sh0 sh"))
            .map(str::to_owned)
            .expect("a shading")
    };
    let level = cm(&pdf_text(blue_to_white()));
    let mut turned = blue_to_white();
    turned.frame_angle = std::f64::consts::FRAC_PI_2;
    assert_ne!(level, cm(&pdf_text(turned)));
}

#[test]
fn png_paints_the_gradient_across_the_region() {
    let png = to_png_model(
        &prepare(&doc(blue_to_white()), false).model,
        &PngOptions::default(),
    )
    .unwrap();
    let img = tiny_skia::Pixmap::decode_png(&png).unwrap();
    let (w, h) = (img.width(), img.height());
    let px = |x: u32, y: u32| img.pixel(x, y).unwrap().demultiply();
    let left = px(w / 6, h / 2);
    let right = px(w * 5 / 6, h / 2);
    // Blue at the left, near white at the right.
    assert!(left.blue() > 200 && left.red() < 120, "{left:?}");
    assert!(right.red() > left.red() + 80, "{left:?} → {right:?}");
}

/// #436: the machine hatch. Lines in the dark are close, none in the white;
/// the model is made for `op`, with `machine` profile or none.
mod hatch {
    use super::*;
    use locus_doc::gradient::GradientMachine;
    use locus_doc::{EngraveMode, EngraveParams, LayerProps, Operation};
    use locus_export::profile::{MachineKind, MachineProfile};
    use locus_export::{ExportModel, Shape, prepare_for, to_dxf_model};

    fn hatched() -> Gradient {
        let mut g = Gradient::linear_from([0, 0, 0]);
        g.machine = GradientMachine::Hatch {
            min_spacing: 0.5,
            max_spacing: 4.0,
            angle: 90.0,
        };
        g
    }

    fn with_operation(g: Gradient, op: Operation) -> Document {
        let mut ed = Editor::new(doc(g));
        ed.apply(&Command::SetLayerProps {
            id: Document::default_layer(),
            props: LayerProps {
                operation: Some(op),
                ..LayerProps::default()
            },
        })
        .unwrap();
        ed.into_document()
    }

    fn plotter() -> MachineProfile {
        let mut p = locus_export::profile::find("lightburn", &[]).unwrap();
        p.machine = MachineKind::Plotter;
        p.bed = None;
        p
    }

    /// Open straight paths: the hatch lines' x positions.
    fn xs(m: &ExportModel) -> Vec<f64> {
        m.layers[0]
            .paths
            .iter()
            .filter(|p| !p.closed && p.segs.len() == 1)
            .filter_map(|p| match p.segs[0].shape {
                Shape::Line(l) => Some(l.a.x),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn plotters_draw_the_gradient_as_lines_by_darkness() {
        let d = with_operation(hatched(), Operation::Draw);
        // Without a plotter it stays a fill.
        let plain = prepare(&d, false).model;
        assert_eq!(plain.fills.len(), 1);
        assert!(xs(&plain).is_empty());
        let m = prepare_for(&d, false, Some(&plotter())).model;
        assert!(m.fills.is_empty(), "lines in its place");
        let x = xs(&m);
        // Vertical lines 0.5 mm apart in a 40 mm box: dense on the dark
        // left, sparse on the right, none at the white end.
        let count = |lo: f64, hi: f64| x.iter().filter(|v| **v > lo && **v < hi).count();
        assert!(count(0.0, 8.0) >= 7, "{}", count(0.0, 8.0));
        assert!(count(0.0, 10.0) > 2 * count(20.0, 30.0));
        assert!(count(20.0, 30.0) > count(32.0, 39.0).max(1));
        assert_eq!(count(39.9, 40.1), 0);
        // Deterministic.
        assert_eq!(m, prepare_for(&d, false, Some(&plotter())).model);
    }

    #[test]
    fn dxf_draws_the_lines_and_svg_keeps_the_gradient() {
        let d = with_operation(hatched(), Operation::Draw);
        let m = prepare(&d, false).model;
        let lines = |b: &[u8]| String::from_utf8_lossy(b).matches("\nLINE").count();
        let dxf = to_dxf_model(&m);
        let none =
            to_dxf_model(&prepare(&with_operation(blue_to_white(), Operation::Draw), false).model);
        assert_eq!(lines(&none), 4, "the rectangle only");
        assert!(lines(&dxf) > 20, "{}", lines(&dxf));
        let svg = String::from_utf8(to_svg_model(&m)).unwrap();
        assert!(svg.contains("linearGradient"));
        let plain = with_operation(blue_to_white(), Operation::Draw);
        let plain = String::from_utf8(to_svg_model(&prepare(&plain, false).model)).unwrap();
        assert_eq!(svg.matches("<path").count(), plain.matches("<path").count());
    }

    #[test]
    fn engrave_hatches_the_gradient_in_place_of_its_fill() {
        let op = |mode| {
            Operation::Engrave(EngraveParams {
                mode,
                hatch_spacing: 0.5,
                hatch_angle: 90.0,
                ..EngraveParams::default()
            })
        };
        let uniform = prepare(
            &with_operation(blue_to_white(), op(EngraveMode::Fill)),
            false,
        )
        .model;
        let n = xs(&uniform).len();
        assert!(n > 70, "{n}");
        let m = prepare(&with_operation(hatched(), op(EngraveMode::Fill)), false).model;
        let k = xs(&m).len();
        assert!(k > 10 && k < n * 3 / 4, "{k} of {n}: thinned by lightness");
        // Line mode fills nothing; offset fill leaves the region to its hatch.
        let line = prepare(&with_operation(hatched(), op(EngraveMode::Line)), false).model;
        assert!(xs(&line).is_empty());
        let rings = prepare(
            &with_operation(hatched(), op(EngraveMode::OffsetFill)),
            false,
        )
        .model;
        assert_eq!(xs(&rings).len(), k);
        assert!(rings.layers[0].paths.iter().all(|p| !p.closed), "no rings");
    }

    /// Cut and Score ignore it, and a hostile spacing makes no hatch.
    /// #599: Always writes the lines in SVG and PDF too, in place of the
    /// gradient; a solid fill beside it stays.
    #[test]
    fn always_is_lines_in_every_format() {
        let mut g = hatched();
        let d = with_operation(g.clone(), Operation::Draw);
        let svg = |d: &Document| {
            String::from_utf8(locus_export::to_svg_model(&prepare(d, false).model)).unwrap()
        };
        assert!(svg(&d).contains("linearGradient"));
        let pdf_before = locus_export::to_pdf_model(&prepare(&d, false).model);
        g.hatch_always = true;
        let d = with_operation(g, Operation::Draw);
        let text = svg(&d);
        assert!(!text.contains("linearGradient") && !text.contains("id=\"fills\""));
        let m = prepare(&d, false).model;
        assert!(m.fills.is_empty() && xs(&m).len() > 10);
        // As many lines as a plotter draws.
        let plot = prepare_for(&d, false, Some(&plotter())).model;
        assert_eq!(xs(&m).len(), xs(&plot).len());
        assert_ne!(locus_export::to_pdf_model(&m), pdf_before);
    }

    #[test]
    fn other_layers_ignore_it_and_the_limits_hold() {
        for op in [
            Operation::Score,
            Operation::Cut(locus_doc::CutParams::default()),
        ] {
            let m = prepare_for(&with_operation(hatched(), op), false, Some(&plotter())).model;
            assert!(xs(&m).is_empty() && m.fills.is_empty());
        }
        let mut g = hatched();
        g.machine = GradientMachine::Hatch {
            min_spacing: 1e-6,
            max_spacing: 1.0,
            angle: 0.0,
        };
        let d = with_operation(g, Operation::Draw);
        assert!(xs(&prepare_for(&d, false, Some(&plotter())).model).is_empty());
    }

    /// #620: the owner's 600 x 600 mm square at 0.3 mm has its lines in
    /// every view of the export; past the limit the report says so, with
    /// a spacing that fits, and the gradient stays a fill.
    #[test]
    fn large_squares_have_their_lines_or_say_why_not() {
        use locus_export::IssueKind;
        let sized = |g: Gradient, side: f64| {
            let mut ed = Editor::new(sized_doc(g, side, side));
            ed.apply(&Command::SetLayerProps {
                id: Document::default_layer(),
                props: LayerProps {
                    operation: Some(Operation::Draw),
                    ..LayerProps::default()
                },
            })
            .unwrap();
            ed.into_document()
        };
        for side in [60.0, 400.0, 600.0, 1000.0] {
            let mut g = hatched();
            g.machine = GradientMachine::Hatch {
                min_spacing: 0.3,
                max_spacing: 2.0,
                angle: 45.0,
            };
            g.hatch_always = true;
            let d = sized(g.clone(), side);
            let p = prepare(&d, false);
            let lines = p.model.layers[0].paths.iter().filter(|p| !p.closed).count();
            assert!(lines as f64 > side / 0.3 * 0.5, "{side} mm: {lines} lines");
            assert!(
                p.report
                    .issues
                    .iter()
                    .all(|i| i.kind != IssueKind::GradientHatch)
            );
            // DXF, and a plotter, agree.
            let plot = prepare_for(&d, false, Some(&plotter())).model;
            assert_eq!(xs(&plot).len(), xs(&p.model).len(), "{side} mm");
        }
        let mut g = hatched();
        g.machine = GradientMachine::Hatch {
            min_spacing: 0.001,
            max_spacing: 2.0,
            angle: 45.0,
        };
        g.hatch_always = true;
        let p = prepare(&sized(g, 600.0), false);
        let issue = p
            .report
            .issues
            .iter()
            .find(|i| i.kind == IssueKind::GradientHatch)
            .expect("said");
        assert!(issue.message.contains("too dense"), "{}", issue.message);
        assert_eq!(issue.entities.len(), 4, "the rectangle's sides");
        assert_eq!(p.model.fills.len(), 1, "kept as a gradient");
    }
}

/// #436: Expand to bands and to hatch.
mod expand {
    use super::*;
    use locus_doc::Sketcher;
    use locus_doc::gradient::GradientMachine;
    use locus_export::gradient_expand::{ExpandGradient, expand_gradient};

    fn key(d: &Document) -> locus_region::RegionKey {
        locus_doc::regions::regions(d)[0].key.clone()
    }

    /// The same sketch and fills (IDs used up by an undone step stay used).
    fn same(a: &Document, b: &Document) -> bool {
        a.entities() == b.entities() && a.region_fills() == b.region_fills()
    }

    /// Every kind: the bands cover the region exactly, in one undo step, and
    /// none keeps a gradient.
    #[test]
    fn bands_divide_the_region() {
        for kind in [
            GradientKind::Linear,
            GradientKind::Radial,
            GradientKind::Elliptical { ratio: 0.5 },
            GradientKind::Conic,
        ] {
            let mut g = blue_to_white();
            g.kind = kind;
            if kind != GradientKind::Linear {
                g.from = Vec2::new(0.5, 0.5);
                g.to = Vec2::new(1.0, 0.5);
            }
            let d = doc(g);
            let mut sk = Sketcher::new(d.clone());
            let cmd = expand_gradient(&d, &key(&d), ExpandGradient::Bands(4)).unwrap();
            sk.apply(&cmd).unwrap();
            let fills: Vec<_> = sk.region_fills().to_vec();
            assert!(sk.regions().len() >= 4, "{kind:?}: {}", sk.regions().len());
            let area: f64 = sk
                .regions()
                .iter()
                .zip(&fills)
                .filter(|(_, f)| f.as_ref().is_some_and(|f| f.painted().is_some()))
                .map(|(r, _)| r.area())
                .sum();
            assert!((area - 800.0).abs() < 1e-3, "{kind:?}: {area}");
            assert!(fills.iter().flatten().all(|f| f.gradient.is_none()));
            let mut colours: Vec<_> = fills.iter().flatten().filter_map(|f| f.painted()).collect();
            colours.sort_unstable();
            colours.dedup();
            assert_eq!(colours.len(), 4, "{kind:?}");
            sk.undo().unwrap();
            assert!(same(sk.document(), &d), "{kind:?}: one undo step");
        }
    }

    #[test]
    fn hatch_becomes_plain_lines() {
        let mut g = blue_to_white();
        let d = doc(g.clone());
        assert!(expand_gradient(&d, &key(&d), ExpandGradient::Hatch).is_err());
        g.machine = GradientMachine::Hatch {
            min_spacing: 1.0,
            max_spacing: 5.0,
            angle: 45.0,
        };
        let d = doc(g);
        let mut sk = Sketcher::new(d.clone());
        let before = sk.document().entities().iter().count();
        sk.apply(&expand_gradient(&d, &key(&d), ExpandGradient::Hatch).unwrap())
            .unwrap();
        assert!(sk.document().entities().iter().count() > before + 20);
        assert!(
            sk.region_fills()
                .iter()
                .flatten()
                .all(|f| f.gradient.is_none())
        );
        sk.undo().unwrap();
        assert!(same(sk.document(), &d));
    }

    #[test]
    fn what_cannot_be_expanded_says_why() {
        let d = doc(blue_to_white());
        let k = key(&d);
        for n in [0, 1, 65] {
            assert!(expand_gradient(&d, &k, ExpandGradient::Bands(n)).is_err());
        }
        let mut gone = k.clone();
        gone.index = 9;
        assert!(expand_gradient(&d, &gone, ExpandGradient::Bands(4)).is_err());
    }
}
