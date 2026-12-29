// SPDX-License-Identifier: AGPL-3.0-or-later
#![allow(clippy::unwrap_used)]
//! Drawings saved before format v58 look and export as they did (#1010).
//! `fixtures/before-v58/*.locus` hold ends stopping just short of a Bézier
//! under a joined shape; `*.txt` were written by the v57 code (dev at
//! 7e38fb4) from each: its joined areas, replaced lines and exports.

use std::fmt::Write;

fn exported(text: &str) -> String {
    let doc = locus_doc::file::load(text).unwrap();
    let regions = locus_doc::regions::regions(&doc);
    let replaced = locus_doc::boolean::replaced(&doc, &regions);
    let mut out = String::new();
    let mut joined: Vec<_> = regions
        .iter()
        .filter(|r| locus_doc::boolean::result_of(&doc, &r.key).is_some())
        .map(|r| format!("{:.3} {}", r.area().abs(), r.holes.len()))
        .collect();
    joined.sort();
    let kept: Vec<_> = replaced.kept.keys().collect();
    writeln!(out, "{joined:?}\n{:?} {kept:?}", replaced.curves).unwrap();
    for fix in [false, true] {
        let model = locus_export::prepare(&doc, fix).model;
        out += &String::from_utf8(locus_export::to_svg_model(&model)).unwrap();
        out += &String::from_utf8(locus_export::to_dxf_model(&model)).unwrap();
    }
    out.replace('\r', "")
}

#[test]
fn drawings_with_short_ends_export_as_they_did() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/before-v58");
    // Listed before anything is written beside them.
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "locus"))
        .collect();
    paths.sort();
    assert_eq!(paths.len(), 5);
    let mut differ = Vec::new();
    for path in paths {
        let mut now = exported(&std::fs::read_to_string(&path).unwrap());
        let was = path.with_extension("txt");
        if std::env::var_os("LOCUS_WRITE_BEFORE").is_some() {
            std::fs::write(&was, &now).unwrap();
        }
        let was = std::fs::read_to_string(was).unwrap().replace('\r', "");
        let mut was = was;
        // Where nothing is joined, what closes is its own painted area, of
        // the same colour: everything but the painted paths is the same.
        // The area painted is pinned in locus-doc.
        if path.file_stem().is_some_and(|n| n == "fills") {
            let lines = |s: &str| {
                let kept = s.lines().filter(|l| !l.contains("<path fill=\"#"));
                kept.collect::<Vec<_>>().join("\n")
            };
            (now, was) = (lines(&now), lines(&was));
        }
        if now != was {
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let lines = now.lines().zip(was.lines()).enumerate();
            let at = lines
                .filter(|(_, (a, b))| a != b)
                .map(|(n, (a, b))| format!("line {n}: {a} | was {b}"))
                .take(6)
                .collect::<Vec<_>>();
            differ.push(format!(
                "{name} ({} lines, was {}): {at:#?}",
                now.lines().count(),
                was.lines().count()
            ));
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n"));
}
