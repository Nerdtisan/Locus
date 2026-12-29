// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strokes added with `apply_deferred` leave the regions to be worked out
//! later (#795): the document, its undo steps and what is read from it come
//! out as with `apply`, and no reader sees regions from before the strokes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::{Boolean, Command, Document, EntityId, Geom, Sketcher};
use locus_geom::Vec2;
use locus_region::BoolOp;

/// One stroke: a closed polygon (or an open polyline) as one command.
fn stroke(s: &Sketcher, pts: &[(f64, f64)], closed: bool) -> Command {
    let n = s.document().next_id();
    let mut commands = Vec::new();
    let add = |geom| Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        style: Default::default(),
        geom,
    };
    for p in pts {
        commands.push(add(Geom::Point {
            pos: Vec2::new(p.0, p.1),
        }));
    }
    let edges = if closed { pts.len() } else { pts.len() - 1 };
    for i in 0..edges {
        commands.push(add(Geom::Line {
            start: EntityId::new(n + i as u64),
            end: EntityId::new(n + ((i + 1) % pts.len()) as u64),
        }));
    }
    Command::Compound {
        label: "Paint stroke".to_owned(),
        commands,
    }
}

const RECT: [(f64, f64); 4] = [(0.0, 0.0), (40.0, 0.0), (40.0, 30.0), (0.0, 30.0)];
const CROSS: [(f64, f64); 2] = [(20.0, -10.0), (20.0, 40.0)];
const SECOND: [(f64, f64); 4] = [(50.0, 0.0), (70.0, 0.0), (70.0, 20.0), (50.0, 20.0)];

fn build(deferred: bool) -> Sketcher {
    let mut s = Sketcher::new(Document::new());
    for (pts, closed) in [(&RECT[..], true), (&CROSS[..], false), (&SECOND[..], true)] {
        let cmd = stroke(&s, pts, closed);
        if deferred {
            s.apply_deferred(&cmd).unwrap();
        } else {
            s.apply(&cmd).unwrap();
        }
    }
    s
}

fn saved(s: &Sketcher) -> String {
    locus_doc::file::save(s.document()).unwrap()
}

#[test]
fn a_deferred_stroke_leaves_the_regions_waiting_until_asked() {
    let s = build(true);
    assert!(s.regions_pending());
    // The old picture is what painting has meanwhile: before all three.
    assert!(s.regions_maybe_stale().regions().is_empty());
    assert!(s.regions_pending(), "painting must not work them out");
    assert_eq!(s.regions().len(), build(false).regions().len());
    assert!(!s.regions_pending());
}

#[test]
fn deferred_and_immediate_give_the_same_document_regions_and_undo() {
    let mut a = build(false);
    let mut b = build(true);
    assert_eq!(saved(&a), saved(&b));
    assert_eq!(a.regions(), b.regions());
    assert_eq!(a.region_fills(), b.region_fills());
    // Undo and redo all the way, comparing at every step.
    while a.editor().can_undo() {
        assert_eq!(a.undo().unwrap(), b.undo().unwrap());
        assert_eq!(saved(&a), saved(&b));
        assert_eq!(a.regions(), b.regions());
    }
    while a.editor().can_redo() {
        assert_eq!(a.redo().unwrap(), b.redo().unwrap());
        assert_eq!(saved(&a), saved(&b));
        assert_eq!(a.regions(), b.regions());
    }
}

#[test]
fn strokes_stack_up_and_one_settle_gives_what_one_by_one_would() {
    let b = build(true);
    // Three strokes in a row, none worked out in between.
    assert!(b.regions_pending());
    assert_eq!(b.regions(), build(false).regions());
}

/// Each reader of what hangs on the regions gets the regions as they are.
#[test]
fn every_reader_sees_fresh_regions_not_the_old_ones() {
    let want = build(false);
    type Reader = Box<dyn Fn(&Sketcher) -> String>;
    let readers: Vec<(&str, Reader)> = vec![
        ("regions", Box::new(|s| format!("{:?}", s.regions()))),
        ("fills", Box::new(|s| format!("{:?}", s.region_fills()))),
        (
            "knocked_out",
            Box::new(|s| format!("{:?}", s.knocked_out())),
        ),
        ("cut_out", Box::new(|s| format!("{:?}", s.cut_out()))),
        (
            "boolean_results",
            Box::new(|s| format!("{:?}", s.boolean_results())),
        ),
        ("shapes", Box::new(|s| format!("{:?}", s.shapes()))),
    ];
    for (name, read) in &readers {
        let s = build(true);
        assert!(s.regions_pending(), "{name}");
        assert_eq!(read(&s), read(&want), "{name}");
        assert!(!s.regions_pending(), "{name}");
    }
}

#[test]
fn only_commands_that_add_strokes_are_deferred() {
    let mut s = build(false);
    let r = s.regions()[0].key.clone();
    let key_of_point = s
        .document()
        .entities()
        .iter()
        .next()
        .map(|(id, _)| id)
        .unwrap();
    let cmds = [
        // An edit of a fill and a toggle: neither adds strokes.
        Command::SetRegionFill {
            regions: vec![r],
            fill: Some(locus_doc::region_fill::RegionFill::colour([1, 2, 3])),
        },
        Command::ToggleConstruction { id: key_of_point },
    ];
    for cmd in &cmds {
        s.apply_deferred(cmd).unwrap();
        assert!(!s.regions_pending(), "{cmd:?}");
    }
    // Undo and redo are immediate too.
    s.undo().unwrap();
    assert!(!s.regions_pending());
    s.redo().unwrap();
    assert!(!s.regions_pending());
}

#[test]
fn a_document_with_a_boolean_never_defers() {
    let mut s = Sketcher::new(Document::new());
    for pts in [&RECT[..], &SECOND[..]] {
        let cmd = stroke(&s, pts, true);
        s.apply(&cmd).unwrap();
    }
    let keys: Vec<_> = s.regions().iter().map(|r| r.key.clone()).collect();
    s.apply(&Command::AddBoolean {
        boolean: Boolean {
            op: BoolOp::Union,
            targets: vec![keys[0].clone()],
            tools: vec![keys[1].clone()],
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        },
    })
    .unwrap();
    let cmd = stroke(&s, &CROSS, false);
    s.apply_deferred(&cmd).unwrap();
    assert!(!s.regions_pending());
}

/// An edit that names things settles first, so it never sees regions from
/// before the stroke.
#[test]
fn a_command_after_a_deferred_stroke_settles_first() {
    let mut s = build(true);
    assert!(s.regions_pending());
    let fresh = build(false);
    let k = fresh.regions()[0].key.clone();
    s.apply(&Command::SetRegionFill {
        regions: vec![k],
        fill: Some(locus_doc::region_fill::RegionFill::colour([9, 9, 9])),
    })
    .unwrap();
    assert!(!s.regions_pending());
}

/// What the old picture shows of a filled shape, against what the rebuilt
/// regions show once a stroke splits it (#795): the same colour and
/// opacity everywhere inside, so only the stroke itself is new.
#[test]
fn a_split_keeps_the_fill_the_old_picture_showed() {
    use locus_doc::region_fill::RegionFill;
    let mut s = Sketcher::new(Document::new());
    let cmd = stroke(&s, &RECT, true);
    s.apply(&cmd).unwrap();
    let k = s.regions()[0].key.clone();
    let fill = RegionFill::colour([200, 30, 30]);
    s.apply(&Command::SetRegionFill {
        regions: vec![k],
        fill: Some(fill.clone()),
    })
    .unwrap();
    let before_fills: Vec<_> = s.region_fills().to_vec();
    let before_n = s.regions().len();
    let cmd = stroke(&s, &CROSS, false);
    s.apply_deferred(&cmd).unwrap();
    // Painting still has the one filled region and its fill.
    let old = s.regions_maybe_stale();
    assert_eq!(old.regions().len(), before_n);
    assert_eq!(old.region_fills(), &before_fills[..]);
    // After the rebuild both halves carry the same fill.
    let halves: Vec<_> = s
        .regions()
        .iter()
        .zip(s.region_fills())
        .filter(|(r, _)| r.area().abs() > 1.0)
        .collect();
    assert_eq!(halves.len(), 2);
    for (_, f) in halves {
        assert_eq!(f.as_ref().map(|f| f.painted()), Some(fill.painted()));
    }
}
