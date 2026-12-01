// SPDX-License-Identifier: AGPL-3.0-or-later
//! Letters filled as regions (#538) in the export model and SVG.
#![allow(clippy::unwrap_used)]

use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, Editor, Geom, TextData};
use locus_geom::Vec2;
use locus_region::RegionKey;
use locus_text::{Align, BundledFont, BundledProvider, FontRef};

/// The letters of `content`, all filled, on a filled rectangle drawn after
/// the text (so its curves have later IDs).
fn doc(content: &str) -> Document {
    let mut ed = Editor::new(Document::new());
    let layer = Document::default_layer();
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
        content,
        FontRef::bundled(BundledFont::Figtree),
        20.0,
        Align::Left,
        1.0,
        &BundledProvider,
    )
    .unwrap();
    t.create_regions = true;
    let text = add(Geom::Text {
        anchor,
        dir,
        text: Box::new(t),
    });
    let lines: Vec<u64> = (0..4)
        .map(|i| {
            add(Geom::Line {
                start: p[i],
                end: p[(i + 1) % 4],
            })
            .get()
        })
        .collect();
    let letters = locus_doc::regions::regions(ed.document())
        .into_iter()
        .filter(|r| r.key.bounds == [text.get()])
        .map(|r| r.key)
        .collect();
    let mut fill = |regions, colour| {
        ed.apply(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill::colour(colour)),
        })
        .unwrap();
    };
    fill(letters, [200, 0, 0]);
    fill(
        vec![RegionKey {
            bounds: lines,
            index: 0,
        }],
        [0, 0, 200],
    );
    ed.into_document()
}

#[test]
fn letters_export_as_fills_over_their_background() {
    let d = doc("oB");
    let model = locus_export::prepare(&d, false).model;
    let fills: Vec<([u8; 3], usize)> = model
        .fills
        .iter()
        .map(|f| (f.colour, f.paths.len()))
        .collect();
    // The rectangle first, though its key sorts after the text's; then the
    // letters with one and two counters.
    assert_eq!(
        fills,
        [([0, 0, 200], 1), ([200, 0, 0], 2), ([200, 0, 0], 3)]
    );
}

/// A long text stays quick to edit (#512): its regions are cached, so an
/// edit elsewhere costs no detection.
#[test]
fn an_edit_elsewhere_reuses_the_letters() {
    let d = doc(&"Letters ".repeat(60));
    let mut sk = locus_doc::Sketcher::new(d);
    let n = sk.regions().len();
    assert!(n > 400);
    let before: Vec<_> = sk.regions().to_vec();
    sk.apply(&Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        geom: Geom::Point {
            pos: Vec2::new(500.0, 0.0),
        },
        style: Default::default(),
    })
    .unwrap();
    assert_eq!(sk.regions(), &before[..]);
}

/// #564: cut out, the background is written with letter-shaped holes, and
/// the counters are part of it, in the model, SVG and PNG alike.
#[test]
fn cut_out_letters_are_holes_in_the_background() {
    let mut ed = Editor::new(doc("oB"));
    let (id, mut geom) = ed
        .document()
        .entities()
        .iter()
        .find(|(_, e)| matches!(e.geom, Geom::Text { .. }))
        .map(|(id, e)| (id, e.geom.clone()))
        .unwrap();
    if let Geom::Text { text, .. } = &mut geom {
        text.cut_out = true;
    }
    ed.apply(&Command::ModifyEntity { id, geom }).unwrap();
    let model = locus_export::prepare(ed.document(), false).model;
    let paths: Vec<usize> = model.fills.iter().map(|f| f.paths.len()).collect();
    // The rectangle, two letters and three counters; then the letters.
    assert_eq!(paths, [6, 2, 3]);
    let svg = String::from_utf8(locus_export::to_svg_model(&model)).unwrap();
    assert!(svg.contains("fill-rule=\"evenodd\""));
    // Without the letters' own fill, the hole shows the page.
    let letters: Vec<RegionKey> = locus_doc::regions::regions(ed.document())
        .into_iter()
        .filter(|r| r.key.bounds == [id.get()])
        .map(|r| r.key)
        .collect();
    let first = locus_doc::regions::regions(ed.document())
        .into_iter()
        .find(|r| r.key == letters[0])
        .unwrap();
    ed.apply(&Command::SetRegionFill {
        regions: letters,
        fill: None,
    })
    .unwrap();
    let m = locus_export::prepare(ed.document(), false).model;
    let b = first.outer.bbox().unwrap();
    let mid = b.min.lerp(b.max, 0.5);
    let at = |p: Vec2| {
        let (lo, hi) = (p - Vec2::new(0.1, 0.1), p + Vec2::new(0.1, 0.1));
        let px = locus_export::png::view(&m, lo, hi, (3, 3), false).unwrap();
        [px[16], px[17], px[18], px[19]]
    };
    assert_eq!(at(mid), [0, 0, 200, 255], "the counter");
    assert_eq!(
        at(Vec2::new(b.min.x + 0.6, mid.y)),
        [0, 0, 0, 0],
        "the letter"
    );
}
