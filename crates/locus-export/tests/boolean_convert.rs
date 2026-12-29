// SPDX-License-Identifier: AGPL-3.0-or-later
//! Convert to shapes (#602, SPEC 6.3; owner 2026-12-08, option A): a
//! boolean's result becomes plain curves with its fill, and the boolean
//! goes, in one undo step. The source curves that only outlined its
//! sources go too, and their fills, so the picture and the cut are what
//! they were. Curves that also outline something else stay and aren't
//! repeated. With Keep sources the sources stay.
#![allow(clippy::unwrap_used)]

use locus_doc::boolean::BooleanResult;
use locus_doc::region_fill::RegionFill;
use locus_doc::{Boolean, BooleanId, Command, Document, Editor, EntityId, Geom, TextData};
use locus_export::boolean_convert::convert_to_shapes;
use locus_export::prepare;
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey};

fn add(ed: &mut Editor, geom: Geom) -> EntityId {
    ed.apply(&Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        style: Default::default(),
        geom,
    })
    .unwrap()
    .entities[0]
}

fn circle(ed: &mut Editor, x: f64, y: f64, radius: f64) -> EntityId {
    let center = add(
        ed,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    );
    add(ed, Geom::Circle { center, radius })
}

fn key_at(ed: &Editor, x: f64, y: f64) -> RegionKey {
    locus_doc::regions::regions(ed.document())
        .into_iter()
        .filter(|r| r.contains(Vec2::new(x, y)))
        .min_by(|a, b| a.area().abs().total_cmp(&b.area().abs()))
        .unwrap()
        .key
}

fn subtract(
    ed: &mut Editor,
    targets: Vec<RegionKey>,
    tools: Vec<RegionKey>,
    keep_sources: bool,
) -> BooleanId {
    let id = ed
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Subtract,
                targets,
                tools,
                result: Some(BooleanResult {
                    style: Default::default(),
                    keep_sources,
                    fill_over: false,
                }),
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0];
    ed.apply(&Command::SetRegionFill {
        regions: vec![RegionKey {
            bounds: vec![id.get()],
            index: 0,
        }],
        fill: Some(RegionFill::colour([0, 0, 200])),
    })
    .unwrap();
    id
}

/// What the export draws and fills, without entity IDs: each path's
/// closure, length and box, and per fill colour the length of its outline.
fn picture(doc: &Document) -> (Vec<String>, Vec<String>) {
    let m = prepare(doc, false).model;
    let mut paths: Vec<String> = m
        .layers
        .iter()
        .flat_map(|l| &l.paths)
        .map(|p| {
            let len: f64 = p.segs.iter().map(|s| s.shape.length()).sum();
            let b = p.bbox().unwrap();
            format!(
                "{} {len:.4} {:.4} {:.4} {:.4} {:.4}",
                p.closed, b.min.x, b.min.y, b.max.x, b.max.y
            )
        })
        .collect();
    paths.sort();
    // Per colour: the same area may be one fill or a fill and an island.
    let mut by_colour: std::collections::BTreeMap<[u8; 3], f64> = Default::default();
    for f in &m.fills {
        let len: f64 = f
            .paths
            .iter()
            .flat_map(|p| &p.segs)
            .map(|s| s.shape.length())
            .sum();
        *by_colour.entry(f.colour).or_default() += len;
    }
    let fills = by_colour
        .iter()
        .map(|(c, len)| format!("{c:?} {len:.4}"))
        .collect();
    (paths, fills)
}

fn convert(ed: &mut Editor, id: BooleanId) {
    let cmd = convert_to_shapes(ed.document(), id).unwrap();
    ed.apply(&cmd).unwrap();
}

/// Two circles, the right one cut from the left: both circles only
/// outlined the sources, so both go; the crescent's two arcs and its blue
/// fill are what is left, drawn and filled as before, in one step.
#[test]
fn a_converted_result_looks_and_cuts_as_before() {
    let mut ed = Editor::new(Document::new());
    let left = circle(&mut ed, 0.0, 0.0, 5.0);
    let right = circle(&mut ed, 6.0, 0.0, 5.0);
    let (a, lens, b) = (
        key_at(&ed, -2.0, 0.0),
        key_at(&ed, 3.0, 0.0),
        key_at(&ed, 8.0, 0.0),
    );
    ed.apply(&Command::SetRegionFill {
        regions: vec![a.clone(), lens.clone(), b.clone()],
        fill: Some(RegionFill::colour([200, 0, 0])),
    })
    .unwrap();
    let id = subtract(&mut ed, vec![a, lens.clone()], vec![lens, b], false);
    let before = picture(ed.document());
    convert(&mut ed, id);
    assert_eq!(ed.undo_label(), Some("Convert to shapes"));
    let doc = ed.document();
    assert!(doc.booleans().is_empty());
    assert!(doc.entity(left).is_none() && doc.entity(right).is_none());
    let arcs = doc
        .entities()
        .iter()
        .filter(|(_, e)| matches!(e.geom, Geom::Arc { .. }))
        .count();
    assert_eq!(arcs, 2);
    assert_eq!(picture(doc), before);
    // The sources' red fills are gone with them; only the blue is stored.
    assert_eq!(doc.region_fills().len(), 1, "{:?}", doc.region_fills());
    ed.undo().unwrap();
    assert_eq!(ed.document().booleans().len(), 1);
    assert!(ed.document().entity(left).is_some());
}

/// A square split at x = 5 with a hole in its left half; the left half
/// minus the hole. The split line also outlines the right half: the new
/// outline has that side, once, and the line itself goes (#866).
#[test]
fn a_shared_side_is_drawn_once_after_converting() {
    let mut ed = Editor::new(Document::new());
    let mut pts = Vec::new();
    for (x, y) in [
        (0.0, 0.0),
        (5.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (5.0, 10.0),
        (0.0, 10.0),
    ] {
        pts.push(add(
            &mut ed,
            Geom::Point {
                pos: Vec2::new(x, y),
            },
        ));
    }
    let line = |ed: &mut Editor, a: usize, b: usize| {
        add(
            ed,
            Geom::Line {
                start: pts[a],
                end: pts[b],
            },
        )
    };
    let left = [
        line(&mut ed, 0, 1),
        line(&mut ed, 4, 5),
        line(&mut ed, 5, 0),
    ];
    let split = line(&mut ed, 1, 4);
    for (a, b) in [(1, 2), (2, 3), (3, 4)] {
        line(&mut ed, a, b);
    }
    let hole = circle(&mut ed, 2.5, 5.0, 1.0);
    let (half, disc) = (key_at(&ed, 1.0, 1.0), key_at(&ed, 2.5, 5.0));
    let id = subtract(&mut ed, vec![half, disc.clone()], vec![disc], false);
    let before = picture(ed.document());
    convert(&mut ed, id);
    let doc = ed.document();
    for e in left.iter().chain([&hole, &split]) {
        assert!(doc.entity(*e).is_none(), "{e:?}");
    }
    // Four new lines and a new circle, one of them along x = 5.
    let lines: Vec<_> = doc
        .entities()
        .iter()
        .filter_map(|(id, _)| doc.line(id))
        .collect();
    let on_split = lines
        .iter()
        .filter(|l| (l.a.x - 5.0).abs() < 1e-9 && (l.b.x - 5.0).abs() < 1e-9)
        .count();
    assert_eq!(on_split, 1);
    // The same lines, each once, and the same fill. Which of the two
    // halves' paths has the shared side may differ.
    let drawn = |p: &(Vec<String>, Vec<String>)| -> f64 {
        p.0.iter()
            .map(|l| l.split(' ').nth(1).unwrap().parse::<f64>().unwrap())
            .sum()
    };
    let after = picture(doc);
    assert!((drawn(&after) - drawn(&before)).abs() < 1e-3);
    assert_eq!(after.1, before.1);
    // The fill is on the new left half, in the same place.
    let k = key_at(&ed, 1.0, 1.0);
    assert_eq!(
        ed.document().region_fill(&k).map(|f| f.fill),
        Some(RegionFill::colour([0, 0, 200]).fill)
    );
}

/// With Keep sources the sources stay, as they were drawn too.
#[test]
fn keep_sources_keeps_them() {
    let mut ed = Editor::new(Document::new());
    let left = circle(&mut ed, 0.0, 0.0, 5.0);
    let right = circle(&mut ed, 6.0, 0.0, 5.0);
    let (a, lens) = (key_at(&ed, -2.0, 0.0), key_at(&ed, 3.0, 0.0));
    let id = subtract(&mut ed, vec![a], vec![lens], true);
    convert(&mut ed, id);
    let doc = ed.document();
    assert!(doc.booleans().is_empty());
    assert!(doc.entity(left).is_some() && doc.entity(right).is_some());
    let arcs = doc
        .entities()
        .iter()
        .filter(|(_, e)| matches!(e.geom, Geom::Arc { .. }))
        .count();
    assert_eq!(arcs, 2);
}

/// A plate minus one letter of a text that stays for its other letters:
/// letters never split other shapes, so the hole can't be made of the
/// text, and repeating its outline would cut it twice. Refused, with what
/// to do; with Cut out on, the text makes the hole and Convert works.
#[test]
fn a_kept_letter_is_refused_unless_the_text_cuts_out() {
    use locus_text::{Align, BundledFont, BundledProvider, FontRef};
    let mut ed = Editor::new(Document::new());
    let mut pts = Vec::new();
    for (x, y) in [(0.0, 0.0), (160.0, 0.0), (160.0, 60.0), (0.0, 60.0)] {
        pts.push(add(
            &mut ed,
            Geom::Point {
                pos: Vec2::new(x, y),
            },
        ));
    }
    for i in 0..4 {
        add(
            &mut ed,
            Geom::Line {
                start: pts[i],
                end: pts[(i + 1) % 4],
            },
        );
    }
    let anchor = add(
        &mut ed,
        Geom::Point {
            pos: Vec2::new(10.0, 15.0),
        },
    );
    let dir = add(
        &mut ed,
        Geom::Point {
            pos: Vec2::new(20.0, 15.0),
        },
    );
    let mut text = TextData::new(
        "test",
        FontRef::bundled(BundledFont::Figtree),
        30.0,
        Align::Left,
        1.0,
        &BundledProvider,
    )
    .unwrap();
    text.create_regions = true;
    let tid = add(
        &mut ed,
        Geom::Text {
            anchor,
            dir,
            text: Box::new(text.clone()),
        },
    );
    let rs = locus_doc::regions::regions(ed.document());
    let plate = rs
        .iter()
        .find(|r| r.key.bounds.len() == 4)
        .unwrap()
        .key
        .clone();
    let letter = rs
        .iter()
        .find(|r| r.key.bounds == [tid.get()])
        .unwrap()
        .key
        .clone();
    let id = subtract(&mut ed, vec![plate], vec![letter], false);
    let why = convert_to_shapes(ed.document(), id).unwrap_err();
    assert_eq!(
        why,
        "Turn on Cut out for the text, or convert the text to curves first"
    );
    // Cut out on: the text makes the hole.
    text.cut_out = true;
    ed.apply(&Command::ModifyEntity {
        id: tid,
        geom: Geom::Text {
            anchor,
            dir,
            text: Box::new(text),
        },
    })
    .unwrap();
    // Every piece of the result blue: with Cut out, the letters' counters
    // are pieces of their own.
    let pieces: Vec<RegionKey> = locus_doc::regions::regions(ed.document())
        .into_iter()
        .filter(|r| r.key.bounds == [id.get()])
        .map(|r| r.key)
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions: pieces,
        fill: Some(RegionFill::colour([0, 0, 200])),
    })
    .unwrap();
    let before = picture(ed.document());
    convert(&mut ed, id);
    assert!(ed.document().entity(tid).is_some());
    assert_eq!(picture(ed.document()), before);
}

/// A boolean that another one uses, or one with no result, is refused.
#[test]
fn what_cant_be_converted_says_why() {
    let mut ed = Editor::new(Document::new());
    circle(&mut ed, 0.0, 0.0, 5.0);
    circle(&mut ed, 6.0, 0.0, 5.0);
    let (a, lens) = (key_at(&ed, -2.0, 0.0), key_at(&ed, 3.0, 0.0));
    let overlay = ed
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Subtract,
                targets: vec![a.clone()],
                tools: vec![lens.clone()],
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0];
    assert_eq!(
        convert_to_shapes(ed.document(), overlay).unwrap_err(),
        "Make it a shape first"
    );
    let id = subtract(&mut ed, vec![a], vec![lens], false);
    let b = key_at(&ed, 8.0, 0.0);
    ed.apply(&Command::AddBoolean {
        boolean: Boolean {
            op: BoolOp::Union,
            targets: vec![RegionKey {
                bounds: vec![id.get()],
                index: 0,
            }],
            tools: vec![b],
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        },
    })
    .unwrap();
    assert_eq!(
        convert_to_shapes(ed.document(), id).unwrap_err(),
        "Another boolean uses this one: convert or remove it first"
    );
}

/// An offset of the shape stays as ordinary lines, in the same step (#939).
#[test]
fn an_offset_of_the_shape_stays_as_ordinary_lines() {
    let mut ed = Editor::new(Document::new());
    circle(&mut ed, 0.0, 0.0, 10.0);
    circle(&mut ed, 0.0, 0.0, 4.0);
    let (ring, hole) = (key_at(&ed, 7.0, 0.0), key_at(&ed, 0.0, 0.0));
    let id = subtract(&mut ed, vec![ring], vec![hole], false);
    let mut s = locus_doc::Sketcher::new(ed.document().clone());
    let offset = s
        .apply(&Command::AddRecipe {
            kind: locus_doc::recipe::RecipeKind::Offset {
                distance: 2.0,
                sharp: true,
                expr: None,
                of: Some(id),
            },
            sources: Vec::new(),
        })
        .unwrap()
        .recipes[0];
    let before = s.document().clone();
    let made: Vec<EntityId> = before.recipe(offset).unwrap().instances().collect();
    assert!(!made.is_empty());

    let cmd = convert_to_shapes(s.document(), id).unwrap();
    s.apply(&cmd).unwrap();
    assert!(s.document().recipe(offset).is_none());
    assert!(s.document().booleans().is_empty());
    for e in &made {
        assert_eq!(s.document().entity(*e), before.entity(*e));
    }
    s.undo().unwrap();
    assert_eq!(s.document().recipe(offset), before.recipe(offset));
    assert!(
        made.iter()
            .all(|e| s.document().entity(*e) == before.entity(*e))
    );
    assert_eq!(s.document().booleans(), before.booleans());
}
