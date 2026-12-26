// SPDX-License-Identifier: AGPL-3.0-or-later
#![allow(clippy::unwrap_used)]
//! Drawings saved before format v55 export the same lines once opened (#870).
//! `fixtures/before-v55/*.locus` and `*.txt` were written by the v54 code
//! (dev at 4d318f6): each drawing, and what that code exported from it.

use std::collections::BTreeMap;

fn dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/before-v55")
}

/// Each layer's outlines as 1 mm pieces (twice their midpoints), and how much
/// engraving lies on it: the drawings' sides are upright or level, on whole
/// millimetres, and the hatch is at 45°.
fn exported(text: &str) -> (String, String) {
    let doc = locus_doc::file::load(text).unwrap();
    let model = locus_export::prepare(&doc, false).model;
    let (mut lines, mut engraving) = (BTreeMap::new(), 0.0);
    for (n, layer) in model.layers.iter().enumerate() {
        for s in layer.paths.iter().flat_map(|p| &p.segs) {
            let (a, b) = (s.start(), s.end());
            if (a.x - b.x).abs() > 1e-6 && (a.y - b.y).abs() > 1e-6 {
                engraving += a.distance(b);
                continue;
            }
            let count = a.distance(b).round() as i64;
            for i in 0..count {
                let p = a.lerp(b, (i as f64 + 0.5) / count as f64);
                let key = (n, (2.0 * p.x).round() as i64, (2.0 * p.y).round() as i64);
                *lines.entry(key).or_insert(0) += 1;
            }
        }
    }
    (format!("{lines:?}"), format!("{engraving:.0}"))
}

#[test]
fn older_files_export_the_lines_they_did() {
    let mut checked = 0;
    for entry in std::fs::read_dir(dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "locus") {
            continue;
        }
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        let was = std::fs::read_to_string(path.with_extension("txt")).unwrap();
        let mut was = was.lines();
        let (lines, engraving) = exported(&text);
        assert_eq!(lines, was.next().unwrap(), "{name}: the lines changed");
        // A shape drawn inside a following boolean was filled on screen but
        // left out of the engraving; it loads ticked, and is now engraved.
        let now_engraved = name == "follow-later-engrave";
        assert_eq!(
            engraving != was.next().unwrap(),
            now_engraved,
            "{name}: engraving"
        );
        // Ticked only where it followed its shapes and had no hole picked
        // with one.
        let doc = locus_doc::file::load(&text).unwrap();
        let ticked = name.starts_with("follow") && !name.contains("picked");
        for b in doc.booleans().values() {
            assert_eq!(b.result.as_ref().unwrap().fill_over, ticked, "{name}");
        }
        // The same drawing as each earlier version wrote it: none before
        // v48 could follow its shapes (#708), and none before v54 kept what
        // was picked.
        let first = if name.starts_with("follow") { 48 } else { 43 };
        for version in first..54 {
            let old = text.replacen(
                "format_version: 54",
                &format!("format_version: {version}"),
                1,
            );
            assert_ne!(old, text);
            assert_eq!(exported(&old).0, lines, "{name} as v{version}");
        }
        checked += 1;
    }
    assert_eq!(checked, 18);
}
