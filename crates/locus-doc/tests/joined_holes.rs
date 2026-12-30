// SPDX-License-Identifier: AGPL-3.0-or-later

#![allow(clippy::unwrap_used)]

//! #883: a drawing with a joined shape, holes and fills, saved before holes
//! already cut were left out of the subtraction.

use locus_doc::region_fill::RegionFill;
use locus_doc::{Fill, Sketcher};
use locus_geom::Vec2;

#[test]
fn a_saved_joined_shape_keeps_its_fills_and_holes() {
    let text = include_str!("fixtures/v58/joined-holes.locus").replace("\r\n", "\n");
    let doc = locus_doc::file::load(&text).unwrap();
    // Byte for byte but for the version a save now writes.
    let now = format!("format_version: {},", locus_doc::file::CURRENT_VERSION);
    let expected = text.replacen("format_version: 58,", &now, 1);
    assert_eq!(locus_doc::file::save(&doc).unwrap(), expected);
    let s = Sketcher::new(doc);
    assert_eq!(s.regions().len(), 12);
    assert_eq!(s.paint_order(), [0, 1, 2, 3, 9, 4, 5, 6, 7, 8, 10, 11]);
    let colour = |rgb| Some(RegionFill::colour(rgb).fill);
    let fill_at = |x: f64, y: f64| -> Option<Fill> {
        // The innermost area there.
        let region = s
            .regions()
            .iter()
            .filter(|r| r.to_area().contains(Vec2::new(x, y)))
            .min_by(|a, b| a.outer.area().total_cmp(&b.outer.area()))?;
        s.document().region_fills().get(&region.key).map(|f| f.fill)
    };
    assert_eq!(fill_at(30.0, 70.0), colour([200, 0, 0]));
    assert_eq!(fill_at(20.0, 26.0), colour([0, 200, 0]));
    assert_eq!(fill_at(20.0, 20.0), None);
    assert_eq!(fill_at(90.0, 50.0), colour([0, 0, 200]));
    assert_eq!(fill_at(110.0, 50.0), colour([0, 0, 200]));
    // The joined shape, with its four holes.
    let result = s.regions().iter().find(|r| r.key.bounds == [38]).unwrap();
    assert_eq!(result.holes.len(), 4);
    assert!(
        (result.to_area().loops.iter().map(|l| l.area()).sum::<f64>() - 9984.7788).abs() < 1e-3
    );
}
