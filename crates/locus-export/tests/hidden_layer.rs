// SPDX-License-Identifier: AGPL-3.0-or-later
//! #1064: a layer with Export on gives the same file whether it is shown or
//! hidden (SPEC §6.3, #503).
#![allow(clippy::unwrap_used)]

use locus_doc::boolean::BooleanResult;
use locus_doc::gradient::Gradient;
use locus_doc::halftone::{DotPattern, Halftone, Tone};
use locus_doc::layer_links::RegionLinks;
use locus_doc::region_fill::RegionFill;
use locus_doc::{
    Boolean, Command, Compensation, CutParams, Document, Editor, EngraveMode, EngraveParams, Geom,
    LayerId, LayerProps, Operation,
};
use locus_export::{prepare, prepare_for, to_dxf_model, to_pdf_model, to_svg_model};
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey};

/// A circle of radius 5 at each of `xs`, on y = 0.
fn circles(xs: &[f64]) -> Editor {
    let mut ed = Editor::new(Document::new());
    for &x in xs {
        let mut add = |geom| {
            ed.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(Geom::Point {
            pos: Vec2::new(x, 0.0),
        });
        add(Geom::Circle {
            center,
            radius: 5.0,
        });
    }
    ed
}

fn keys(ed: &Editor) -> Vec<RegionKey> {
    locus_doc::regions::regions(ed.document())
        .into_iter()
        .map(|r| r.key)
        .collect()
}

fn set_layer(ed: &mut Editor, props: LayerProps) {
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props,
    })
    .unwrap();
}

fn operation(ed: &mut Editor, op: Operation) {
    set_layer(
        ed,
        LayerProps {
            operation: Some(op),
            ..Default::default()
        },
    );
}

fn cut() -> Operation {
    Operation::Cut(CutParams {
        kerf_width: 0.0,
        compensation: Compensation::None,
        passes: 1,
    })
}

/// Two overlapping circles joined into one shape on a Cut layer.
fn joined(op: BoolOp) -> Editor {
    let mut ed = circles(&[0.0, 6.0]);
    let at = |x: f64| {
        locus_doc::regions::regions(ed.document())
            .into_iter()
            .find(|r| r.contains(Vec2::new(x, 0.0)))
            .unwrap()
            .key
    };
    let (left, lens, right) = (at(-2.0), at(3.0), at(8.0));
    ed.apply(&Command::AddBoolean {
        boolean: Boolean {
            op,
            targets: vec![left, lens.clone()],
            tools: vec![lens, right],
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        },
    })
    .unwrap();
    operation(&mut ed, cut());
    ed
}

fn filled(fill: RegionFill, op: Option<Operation>) -> Editor {
    let mut ed = circles(&[0.0]);
    let regions = keys(&ed);
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(fill),
    })
    .unwrap();
    if let Some(op) = op {
        operation(&mut ed, op);
    }
    ed
}

/// The three files, and how many booleans the export couldn't work out.
fn written(ed: &Editor) -> (Vec<u8>, Vec<u8>, Vec<u8>, usize) {
    let m = prepare(ed.document(), false).model;
    let broken = m.layers.iter().map(|l| l.broken_booleans.len()).sum();
    (to_svg_model(&m), to_pdf_model(&m), to_dxf_model(&m), broken)
}

fn same_hidden(mut ed: Editor) {
    let shown = written(&ed);
    set_layer(
        &mut ed,
        LayerProps {
            visible: Some(false),
            ..Default::default()
        },
    );
    let hidden = written(&ed);
    let same = [
        ("SVG", shown.0 == hidden.0),
        ("PDF", shown.1 == hidden.1),
        ("DXF", shown.2 == hidden.2),
        ("broken booleans", shown.3 == hidden.3),
    ];
    let differ: Vec<_> = same.iter().filter(|(_, s)| !s).map(|(n, _)| *n).collect();
    assert!(differ.is_empty(), "hidden differs in {differ:?}");
}

#[test]
fn a_hidden_union_exports_the_same() {
    same_hidden(joined(BoolOp::Union));
}

#[test]
fn a_hidden_subtract_exports_the_same() {
    same_hidden(joined(BoolOp::Subtract));
}

#[test]
fn a_hidden_fill_exports_the_same() {
    same_hidden(filled(RegionFill::colour([200, 0, 0]), None));
}

#[test]
fn a_hidden_hatch_exports_the_same() {
    let engrave = Operation::Engrave(EngraveParams {
        mode: EngraveMode::Fill,
        hatch_spacing: 0.5,
        ..EngraveParams::default()
    });
    same_hidden(filled(RegionFill::colour([200, 0, 0]), Some(engrave)));
}

#[test]
fn hidden_halftone_holes_export_the_same() {
    let dots = Halftone {
        tone: Tone::Even,
        angle: 0.0,
        spacing: 2.0,
        smallest: 0.0,
        largest: 1.0,
        cut_holes: true,
        pattern: DotPattern::default(),
        ..Halftone::default()
    };
    let fill = RegionFill {
        halftone: Some(Box::new(dots)),
        ..RegionFill::colour([200, 0, 0])
    };
    same_hidden(filled(fill, Some(cut())));
}

#[test]
fn a_hidden_gradient_exports_the_same() {
    let fill = RegionFill {
        gradient: Some(Box::new(Gradient::linear_from([200, 0, 0]))),
        ..RegionFill::colour([200, 0, 0])
    };
    same_hidden(filled(fill, None));
}

#[test]
fn a_hidden_layer_with_export_off_stays_out() {
    let mut ed = joined(BoolOp::Union);
    set_layer(
        &mut ed,
        LayerProps {
            visible: Some(false),
            export_enabled: Some(false),
            ..Default::default()
        },
    );
    let made = prepare(ed.document(), false);
    assert!(made.model.layers.is_empty() && made.model.fills.is_empty());
}

/// The regions of the adjusted copy aren't the drawing's, so none are handed
/// back for it, and the drawing is left as it was.
#[test]
fn exporting_a_hidden_layer_changes_nothing() {
    let mut ed = joined(BoolOp::Subtract);
    assert!(prepare(ed.document(), false).searched.is_some());
    set_layer(
        &mut ed,
        LayerProps {
            visible: Some(false),
            ..Default::default()
        },
    );
    let before = ed.document().clone();
    assert!(prepare(ed.document(), false).searched.is_none());
    assert!(*ed.document() == before);
}

/// A union of a disc on a shown layer with one on a hidden layer: the result
/// once, on the first one's layer, and neither source.
#[test]
fn a_union_across_a_shown_and_a_hidden_layer_is_written_once() {
    let mut ed = circles(&[0.0]);
    let second = ed
        .apply(&Command::AddLayer {
            name: "second".to_owned(),
            colour: [0, 0, 0],
            operation: cut(),
        })
        .unwrap()
        .layers[0];
    let mut add = |geom| {
        ed.apply(&Command::AddEntity {
            layer: second,
            construction: false,
            style: Default::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    };
    let center = add(Geom::Point {
        pos: Vec2::new(6.0, 0.0),
    });
    add(Geom::Circle {
        center,
        radius: 5.0,
    });
    let regions = locus_doc::regions::regions(ed.document());
    let at = |x: f64| {
        let r = regions.iter().find(|r| r.contains(Vec2::new(x, 0.0)));
        r.unwrap().key.clone()
    };
    let (left, right) = (at(-2.0), at(8.0));
    ed.apply(&Command::AddBoolean {
        boolean: Boolean {
            op: BoolOp::Union,
            targets: vec![left],
            tools: vec![right],
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        },
    })
    .unwrap();
    let shown = written(&ed);
    ed.apply(&Command::SetLayerProps {
        id: second,
        props: LayerProps {
            visible: Some(false),
            ..Default::default()
        },
    })
    .unwrap();
    assert!(written(&ed) == shown);
    let model = prepare(ed.document(), false).model;
    let paths: Vec<usize> = model.layers.iter().map(|l| l.paths.len()).collect();
    assert_eq!(paths, [1]);
}

/// A rectangle filled, with letters cut out of it.
#[test]
fn hidden_cut_out_letters_export_the_same() {
    use locus_doc::TextData;
    use locus_text::{Align, BundledFont, BundledProvider, FontRef};
    let mut ed = Editor::new(Document::new());
    let mut add = |geom| {
        ed.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    };
    let mut pt = |x, y| {
        add(Geom::Point {
            pos: Vec2::new(x, y),
        })
    };
    let (anchor, dir) = (pt(0.0, 0.0), pt(10.0, 0.0));
    let p = [
        pt(-20.0, -20.0),
        pt(200.0, -20.0),
        pt(200.0, 60.0),
        pt(-20.0, 60.0),
    ];
    let mut t = TextData::new(
        "Ab",
        FontRef::bundled(BundledFont::Figtree),
        20.0,
        Align::Left,
        1.0,
        &BundledProvider,
    )
    .unwrap();
    t.create_regions = true;
    t.cut_out = true;
    add(Geom::Text {
        anchor,
        dir,
        text: Box::new(t),
    });
    for i in 0..4 {
        add(Geom::Line {
            start: p[i],
            end: p[(i + 1) % 4],
        });
    }
    let regions = keys(&ed);
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill::colour([200, 0, 0])),
    })
    .unwrap();
    same_hidden(ed);
}

/// A disc on each of two layers, overlapping: the layers, and A's two
/// pieces filled in different colours.
fn overlapping(interact: bool, knockout: bool) -> (Editor, LayerId, LayerId) {
    let mut ed = circles(&[0.0]);
    let a = Document::default_layer();
    let b = ed
        .apply(&Command::AddLayer {
            name: "second".to_owned(),
            colour: [0, 0, 0],
            operation: cut(),
        })
        .unwrap()
        .layers[0];
    let mut add = |geom| {
        ed.apply(&Command::AddEntity {
            layer: b,
            construction: false,
            style: Default::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    };
    let center = add(Geom::Point {
        pos: Vec2::new(6.0, 0.0),
    });
    add(Geom::Circle {
        center,
        radius: 5.0,
    });
    if interact {
        ed.apply(&Command::SetLayersInteract { on: true }).unwrap();
    } else {
        for (id, other) in [(a, b), (b, a)] {
            let links = RegionLinks {
                cut_by: vec![other],
                knockout_by: Vec::new(),
            };
            ed.apply(&Command::SetLayerRegions { id, links }).unwrap();
        }
    }
    let regions = locus_doc::regions::regions(ed.document());
    for (x, colour) in [(-3.0, [200, 0, 0]), (3.0, [0, 200, 0])] {
        let on_a = regions.iter().find(|r| {
            locus_doc::regions::layer_of(ed.document(), r) == Some(a)
                && r.contains(Vec2::new(x, 0.0))
        });
        let key = on_a.unwrap().key.clone();
        ed.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(RegionFill::colour(colour)),
        })
        .unwrap();
    }
    if knockout {
        let mut links = ed.document().layer(a).unwrap().regions.clone();
        links.knockout_by = vec![b];
        ed.apply(&Command::SetLayerRegions { id: a, links })
            .unwrap();
    }
    (ed, a, b)
}

fn hide(ed: &mut Editor, id: LayerId) {
    ed.apply(&Command::SetLayerProps {
        id,
        props: LayerProps {
            visible: Some(false),
            ..Default::default()
        },
    })
    .unwrap();
}

/// Layers hidden together cut each other as when shown, so a fill on a
/// piece one made of the other is still written.
#[test]
fn layers_hidden_together_export_as_when_shown() {
    for interact in [true, false] {
        let (mut ed, a, b) = overlapping(interact, false);
        let shown = written(&ed);
        assert_eq!(prepare(ed.document(), false).model.fills.len(), 2);
        hide(&mut ed, b);
        hide(&mut ed, a);
        assert!(written(&ed) == shown, "{interact}");
    }
}

#[test]
fn a_hidden_layer_knocks_out_another_hidden_one_as_when_shown() {
    let plain = written(&overlapping(false, false).0);
    let (mut ed, a, b) = overlapping(false, true);
    let shown = written(&ed);
    assert!(shown != plain, "the knockout takes something out");
    hide(&mut ed, b);
    hide(&mut ed, a);
    assert!(written(&ed) == shown);
}

/// #1043 with #1064: a halftone on a hidden, exported layer is drawn by a pen
/// and engraved as when shown.
#[test]
fn a_hidden_halftone_is_drawn_and_engraved_as_when_shown() {
    let engrave = Operation::Engrave(EngraveParams {
        mode: EngraveMode::Fill,
        hatch_spacing: 0.2,
        ..EngraveParams::default()
    });
    for (op, profile) in [(None, "hpgl"), (Some(engrave), "lightburn")] {
        let fill = RegionFill {
            halftone: Some(Box::new(Halftone {
                tone: Tone::Even,
                spacing: 2.0,
                smallest: 0.0,
                largest: 1.0,
                ..Halftone::default()
            })),
            ..RegionFill::colour([200, 0, 0])
        };
        let mut ed = filled(fill, op);
        let machine = locus_export::profile::find(profile, &[]).unwrap();
        let marks = |ed: &Editor| {
            let m = prepare_for(ed.document(), false, Some(&machine)).model;
            let paths: Vec<_> = m.layers.iter().map(|l| l.paths.clone()).collect();
            let holes: Vec<_> = m.layers.iter().map(|l| l.holes.clone()).collect();
            let notes: Vec<_> = m.layers.iter().map(|l| l.dot_notes.clone()).collect();
            (paths, holes, notes)
        };
        let shown = marks(&ed);
        assert!(shown.2.iter().flatten().any(|n| n.dots > 0), "{profile}");
        set_layer(
            &mut ed,
            LayerProps {
                visible: Some(false),
                ..Default::default()
            },
        );
        assert!(marks(&ed) == shown, "{profile}");
    }
}
