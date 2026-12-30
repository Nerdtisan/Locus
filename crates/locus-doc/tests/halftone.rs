// SPDX-License-Identifier: AGPL-3.0-or-later

//! #1043: a halftone goes wherever a fill goes (SPEC §6.3).
#![allow(clippy::unwrap_used)]

use locus_doc::halftone::Halftone;
use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, EntityId, Geom, RecipeKind, Sketcher};
use locus_geom::Vec2;

fn add(s: &mut Sketcher, geom: Geom) -> EntityId {
    s.apply(&Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        style: Default::default(),
        geom,
    })
    .unwrap()
    .entities[0]
}

fn point(s: &mut Sketcher, x: f64, y: f64) -> EntityId {
    add(
        s,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    )
}

fn halftone() -> RegionFill {
    RegionFill {
        halftone: Some(Box::new(Halftone {
            angle: 20.0,
            ..Halftone::default()
        })),
        ..RegionFill::colour([10, 20, 30])
    }
}

/// A filled 10 × 6 rectangle and its four lines.
fn rectangle() -> (Sketcher, Vec<EntityId>) {
    let mut s = Sketcher::new(Document::new());
    let p = [(0.0, 0.0), (10.0, 0.0), (10.0, 6.0), (0.0, 6.0)].map(|(x, y)| point(&mut s, x, y));
    let lines = (0..4)
        .map(|i| {
            add(
                &mut s,
                Geom::Line {
                    start: p[i],
                    end: p[(i + 1) % 4],
                },
            )
        })
        .collect();
    let key = s.regions()[0].key.clone();
    s.apply(&Command::SetRegionFill {
        regions: vec![key],
        fill: Some(halftone()),
    })
    .unwrap();
    (s, lines)
}

/// The halftone of every filled region.
fn shown(s: &Sketcher) -> Vec<Halftone> {
    s.region_fills()
        .iter()
        .flatten()
        .map(|f| *f.halftone.clone().unwrap())
        .collect()
}

#[test]
fn a_mirrored_copy_takes_a_flipped_halftone_and_explode_keeps_it() {
    let (mut s, lines) = rectangle();
    let a = point(&mut s, 20.0, -5.0);
    let b = point(&mut s, 20.0, 15.0);
    let axis = add(&mut s, Geom::Line { start: a, end: b });
    let recipe = s
        .apply(&Command::AddRecipe {
            kind: RecipeKind::Mirror { axis },
            sources: lines,
        })
        .unwrap()
        .recipes[0];
    s.apply(&Command::SetRecipeInclude {
        id: recipe,
        fill: true,
        style: true,
    })
    .unwrap();
    let both = shown(&s);
    assert_eq!(both.len(), 2);
    assert_ne!(both[0].frame_flip, both[1].frame_flip);
    assert_eq!(both[0].angle, both[1].angle);
    s.apply(&Command::ExplodeRecipe { id: recipe }).unwrap();
    assert_eq!(shown(&s), both);
}

#[test]
fn an_inserted_drawing_brings_its_halftone() {
    let (s, _) = rectangle();
    let text = locus_doc::file::save(s.document()).unwrap();
    let mut into = Sketcher::new(Document::new());
    into.apply(&Command::InsertDrawing {
        text,
        offset: Vec2::new(5.0, 5.0),
    })
    .unwrap();
    assert_eq!(shown(&into), shown(&s));
}
