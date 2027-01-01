// SPDX-License-Identifier: AGPL-3.0-or-later

//! Integration tests: drive the `locus-cli` binary against fixtures (SPEC §14).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Command, Output};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn cli(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_locus-cli"))
        .args(args)
        .output()
        .unwrap()
}

fn s(x: &str) -> &std::ffi::OsStr {
    x.as_ref()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("locus-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn info_reports_counts_dof_and_status() {
    let f = fixture("plate.locus");
    let out = cli(&[s("info"), f.as_os_str()]);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    for line in [
        "entities: 11",
        "  lines: 4",
        "  circles: 1",
        "  arcs: 0",
        "constraints: 8",
        "solve: converged",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing `{line}` in:\n{text}"
        );
    }
    assert!(text.contains("dof: "));
    assert!(text.contains("status: "));
}

/// #943: the CLI takes a drawing under either ending.
#[test]
fn a_drawing_named_lcs_is_read_the_same() {
    let copy = scratch("plate-copy.LCS");
    std::fs::copy(fixture("plate.locus"), &copy).unwrap();
    let out = cli(&[s("info"), copy.as_os_str()]);
    assert!(out.status.success());
    let old = cli(&[s("info"), fixture("plate.locus").as_os_str()]);
    assert_eq!(out.stdout, old.stdout);
}

#[test]
fn export_svg_matches_golden() {
    let out_path = scratch("plate.svg");
    let f = fixture("plate.locus");
    let out = cli(&[
        s("export"),
        f.as_os_str(),
        s("--format"),
        s("svg"),
        s("--out"),
        out_path.as_os_str(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got = std::fs::read_to_string(&out_path).unwrap();
    let golden = std::fs::read_to_string(fixture("plate.svg"))
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(got, golden);
}

/// #1064: a hidden layer goes out from the CLI as the app writes it, its
/// fill with it.
#[test]
fn a_hidden_layers_fill_is_exported_as_the_app_writes_it() {
    use locus_doc::{Command, Document, Editor, Geom, LayerProps};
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
    let center = add(Geom::Point {
        pos: locus_geom::Vec2::ZERO,
    });
    add(Geom::Circle {
        center,
        radius: 5.0,
    });
    let regions = locus_doc::regions::regions(ed.document());
    ed.apply(&Command::SetRegionFill {
        regions: regions.into_iter().map(|r| r.key).collect(),
        fill: Some(locus_doc::region_fill::RegionFill::colour([200, 0, 0])),
    })
    .unwrap();
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props: LayerProps {
            visible: Some(false),
            ..Default::default()
        },
    })
    .unwrap();
    let input = scratch("hidden-fill.lcs");
    std::fs::write(&input, locus_doc::file::save(ed.document()).unwrap()).unwrap();
    let out_path = scratch("hidden-fill.svg");
    let out = cli(&[
        s("export"),
        input.as_os_str(),
        s("--format"),
        s("svg"),
        s("--out"),
        out_path.as_os_str(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let app = locus_export::prepare(ed.document(), false).model;
    assert!(!app.fills.is_empty());
    assert_eq!(
        std::fs::read(&out_path).unwrap(),
        locus_export::to_svg_model(&app)
    );
}

/// #883: the export of a joined shape with holes is as it was when holes
/// already cut were still subtracted.
#[test]
fn a_joined_shape_with_holes_exports_as_before() {
    let out_path = scratch("joined-holes.svg");
    let f = fixture("../../../locus-doc/tests/fixtures/v58/joined-holes.locus");
    let out = cli(&[
        s("export"),
        f.as_os_str(),
        s("--format"),
        s("svg"),
        s("--force"),
        s("--out"),
        out_path.as_os_str(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got = std::fs::read_to_string(&out_path).unwrap();
    let golden = std::fs::read_to_string(fixture("joined-holes.svg"))
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(got, golden);
}

#[test]
fn missing_file_fails_without_echoing_the_path() {
    let missing = scratch("does-not-exist.locus");
    let out = cli(&[s("info"), missing.as_os_str()]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.starts_with("error: "));
    assert!(!err.contains("does-not-exist"));
}

#[test]
fn malformed_file_fails_cleanly_and_writes_nothing() {
    let bad = scratch("bad.locus");
    std::fs::write(&bad, "this is not a locus file").unwrap();
    let out_path = scratch("bad.svg");
    let out = cli(&[
        s("export"),
        bad.as_os_str(),
        s("--format"),
        s("svg"),
        s("--out"),
        out_path.as_os_str(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("not a valid Locus drawing")
    );
    assert!(!out_path.exists());
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(cli(&[]).status.code(), Some(2));
    assert_eq!(cli(&[s("frobnicate")]).status.code(), Some(2));
    let f = fixture("plate.locus");
    let out = cli(&[
        s("export"),
        f.as_os_str(),
        s("--format"),
        s("hpgl"),
        s("--out"),
        s("x"),
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(cli(&[s("validate")]).status.code(), Some(2));
    let out = cli(&[s("export"), f.as_os_str(), s("--out"), s("x")]);
    assert_eq!(out.status.code(), Some(2));
}

fn run_export(input: &str, format: &str, out: &std::path::Path, extra: &[&str]) -> Output {
    let f = fixture(input);
    let mut args: Vec<&std::ffi::OsStr> = vec![
        s("export"),
        f.as_os_str(),
        s("--format"),
        s(format),
        s("--out"),
        out.as_os_str(),
    ];
    args.extend(extra.iter().map(|a| s(a)));
    cli(&args)
}

fn validate(input: &str, extra: &[&str]) -> (Option<i32>, String) {
    let f = fixture(input);
    let mut args: Vec<&std::ffi::OsStr> = vec![s("validate"), f.as_os_str()];
    args.extend(extra.iter().map(|a| s(a)));
    let out = cli(&args);
    (out.status.code(), String::from_utf8(out.stdout).unwrap())
}

#[test]
fn validate_clean_file_exits_0() {
    let (code, text) = validate("plate.locus", &[]);
    assert_eq!(code, Some(0));
    assert!(text.contains("0 error(s), 0 warning(s)"), "{text}");
}

#[test]
fn validate_reports_open_path_with_entity_ids_and_exits_1() {
    let (code, text) = validate("open.locus", &[]);
    assert_eq!(code, Some(1));
    assert!(text.contains("error: layer \"Cut\": open path"), "{text}");
    assert!(
        text.contains("[entities 7, 8, 9]") || text.contains("[entities 9, 8, 7]"),
        "{text}"
    );
}

#[test]
fn validate_fix_resolves_duplicates_but_not_open_paths() {
    let (code, text) = validate("dup.locus", &[]);
    assert_eq!(code, Some(1));
    assert!(text.contains("double cut"), "{text}");
    let (code, text) = validate("dup.locus", &["--fix"]);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("fixed: "), "{text}");
    let (code, _) = validate("open.locus", &["--fix"]);
    assert_eq!(code, Some(1));
}

#[test]
fn export_is_blocked_by_errors_unless_forced_or_fixed() {
    let blocked = scratch("blocked.svg");
    let out = run_export("open.locus", "svg", &blocked, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("blocked by validation"));
    assert!(!blocked.exists());

    let forced = scratch("forced.svg");
    assert!(
        run_export("open.locus", "svg", &forced, &["--force"])
            .status
            .success()
    );
    assert!(forced.exists());

    let fixed = scratch("fixed.dxf");
    assert!(
        run_export("dup.locus", "dxf", &fixed, &["--fix"])
            .status
            .success()
    );
    // The duplicate edge is gone: exactly four LINEs remain.
    let dxf = std::fs::read_to_string(&fixed).unwrap();
    assert_eq!(
        dxf.matches(
            "
LINE
"
        )
        .count(),
        4
    );
}

#[test]
fn export_pdf_and_dxf_from_the_cli() {
    let pdf = scratch("plate.pdf");
    assert!(run_export("plate.locus", "pdf", &pdf, &[]).status.success());
    let bytes = std::fs::read(&pdf).unwrap();
    assert!(bytes.starts_with(b"%PDF-1.5"));
    assert!(bytes.ends_with(
        b"%%EOF
"
    ));

    let dxf = scratch("plate.dxf");
    assert!(run_export("plate.locus", "dxf", &dxf, &[]).status.success());
    let text = std::fs::read_to_string(&dxf).unwrap();
    assert!(text.contains("AC1009") && text.contains("CIRCLE"));
}

/// `export --format png` (#332): the resolution and background options.
#[test]
fn export_png_with_resolution_and_background() {
    let png = scratch("plate.png");
    let out = run_export(
        "plate.locus",
        "png",
        &png,
        &["--width-px", "400", "--background", "white"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = std::fs::read(&png).unwrap();
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    // IHDR: width is the big-endian u32 at bytes 16..20.
    assert_eq!(
        u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
        400
    );
    // PNG options on another format, or both resolutions, are usage errors.
    let svg = scratch("plate-dpi.svg");
    assert_eq!(
        run_export("plate.locus", "svg", &svg, &["--dpi", "300"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run_export(
            "plate.locus",
            "png",
            &png,
            &["--dpi", "300", "--width-px", "9"]
        )
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        run_export("plate.locus", "png", &png, &["--dpi", "-1"])
            .status
            .code(),
        Some(2)
    );
}

/// #649: `--gradients` picks gradient, lines or both; a gradient with no
/// hatch settings stays a gradient, and a warning says how many.
#[test]
fn export_gradients_as_lines_or_both() {
    let text = |mode: &str| {
        let svg = scratch(&format!("gradients-{mode}.svg"));
        let out = run_export("gradients.locus", "svg", &svg, &["--gradients", mode]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (
            std::fs::read_to_string(&svg).unwrap(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (gradient, warn) = text("gradient");
    assert_eq!(gradient.matches("<linearGradient").count(), 2);
    assert!(warn.is_empty(), "{warn}");
    let (lines, warn) = text("lines");
    assert_eq!(lines.matches("<linearGradient").count(), 1);
    assert!(
        warn.contains("warning: 1 gradient has no hatch settings and stays a gradient"),
        "{warn}"
    );
    let (both, _) = text("both");
    assert_eq!(both.matches("<linearGradient").count(), 3);
    // Not a gradient format, or not a mode: usage errors.
    let dxf = scratch("gradients.dxf");
    assert_eq!(
        run_export("gradients.locus", "dxf", &dxf, &["--gradients", "lines"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run_export("gradients.locus", "svg", &dxf, &["--gradients", "some"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn profiles_lists_the_presets() {
    let out = cli(&[s("profiles")]);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    for id in [
        "lightburn",
        "cricut",
        "silhouette-basic-24",
        "hpgl",
        "generic-dxf",
    ] {
        assert!(
            text.lines().any(|l| l.starts_with(&format!("{id}\t"))),
            "{id}"
        );
    }
    assert!(text.contains("lightburn\tsvg\t400x400mm"));
    assert_eq!(cli(&[s("profiles"), s("x")]).status.code(), Some(2));
}

fn export_profile(args: &[&str], out_path: &std::path::Path) -> Output {
    let f = fixture("plate.locus");
    let mut a: Vec<&std::ffi::OsStr> = vec![s("export"), f.as_os_str()];
    a.extend(args.iter().map(|x| s(x)));
    a.extend([s("--out"), out_path.as_os_str()]);
    cli(&a)
}

#[test]
fn export_with_a_profile_uses_its_format_and_colours() {
    // Generic SVG keeps the layer colours: identical to a plain SVG export.
    let generic = scratch("generic.svg");
    assert!(
        export_profile(&["--profile", "generic-svg"], &generic)
            .status
            .success()
    );
    let golden = std::fs::read_to_string(fixture("plate.svg"))
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(std::fs::read_to_string(&generic).unwrap(), golden);
    // LightBurn cuts in red.
    let lb = scratch("lb.svg");
    assert!(
        export_profile(&["--profile", "lightburn"], &lb)
            .status
            .success()
    );
    assert!(
        std::fs::read_to_string(&lb)
            .unwrap()
            .contains("stroke=\"#ff0000\"")
    );
    // DXF preset, and a matching explicit --format is accepted.
    let dxf = scratch("sil.dxf");
    assert!(
        export_profile(
            &["--profile", "silhouette-basic-12", "--format", "dxf"],
            &dxf
        )
        .status
        .success()
    );
    assert!(std::fs::read_to_string(&dxf).unwrap().contains("SECTION"));
}

/// #419: with no --format or --profile, export uses the document's own
/// machine profile; an explicit --format still gets its colours.
#[test]
fn export_defaults_to_the_documents_profile() {
    let text = std::fs::read_to_string(fixture("plate.locus")).unwrap();
    let mut ed = locus_doc::Editor::new(locus_doc::file::load(&text).unwrap());
    ed.apply(&locus_doc::Command::SetProfile {
        id: Some("lightburn".to_owned()),
    })
    .unwrap();
    let input = scratch("plate-lightburn.locus");
    std::fs::write(&input, locus_doc::file::save(ed.document()).unwrap()).unwrap();
    let run = |extra: &[&str], out: &std::path::Path| {
        let mut a: Vec<&std::ffi::OsStr> = vec![s("export"), input.as_os_str()];
        a.extend(extra.iter().map(|x| s(x)));
        a.extend([s("--out"), out.as_os_str()]);
        cli(&a)
    };
    let svg = scratch("plate-lightburn.svg");
    let out = run(&[], &svg);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        std::fs::read_to_string(&svg)
            .unwrap()
            .contains("stroke=\"#ff0000\"")
    );
    let pdf = scratch("plate-lightburn.pdf");
    assert!(run(&["--format", "pdf"], &pdf).status.success());
    // A document without a profile still needs one of the options.
    let x = scratch("x.svg");
    let f = fixture("plate.locus");
    assert_eq!(
        cli(&[s("export"), f.as_os_str(), s("--out"), x.as_os_str()])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn profile_usage_errors_exit_2() {
    let x = scratch("never.out");
    for args in [
        &["--profile", "nope"][..],
        &["--profile", "lightburn", "--format", "dxf"],
        // HPGL needs the exporter plugin, which is not loaded here.
        &["--profile", "hpgl"],
        &["--profile", "lightburn", "--profile-file", "p.json"],
    ] {
        assert_eq!(export_profile(args, &x).status.code(), Some(2), "{args:?}");
    }
    assert!(!x.exists());
}

#[test]
fn profile_file_is_validated() {
    let ok = scratch("mine.json");
    let mut p = locus_export::profile::find("generic-svg", &[]).unwrap();
    p.id = "mine".into();
    std::fs::write(&ok, p.to_json().unwrap()).unwrap();
    let out_path = scratch("mine.svg");
    let ok_arg = ok.to_string_lossy().into_owned();
    assert!(
        export_profile(&["--profile-file", &ok_arg], &out_path)
            .status
            .success()
    );
    let bad = scratch("bad.json");
    std::fs::write(&bad, "{\"id\":\"../x\"}").unwrap();
    let bad_arg = bad.to_string_lossy().into_owned();
    let out = export_profile(&["--profile-file", &bad_arg], &scratch("bad.svg"));
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("bad.json"), "no paths in messages");
}

/// #291: `export --per-layer --out <dir>` writes one file per exported layer,
/// named `<document>-<layer>.<ext>`, byte-identical to the library's
/// per-layer goldens (same canvas in every file).
#[test]
fn export_per_layer_writes_one_file_per_exported_layer() {
    let dir = scratch("per-layer-out");
    let _ = std::fs::remove_dir_all(&dir);
    let f = fixture("layers.locus");
    let out = cli(&[
        s("export"),
        f.as_os_str(),
        s("--format"),
        s("svg"),
        s("--per-layer"),
        s("--force"), // the fixture's lone line is an open path on a Cut layer
        s("--out"),
        dir.as_os_str(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["layers-Layer 1.svg", "layers-Score.svg", "layers-Vinyl.svg"]
    );
    let golden =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../locus-export/tests/fixtures/per-layer");
    for n in &names {
        let norm = |b: Vec<u8>| String::from_utf8_lossy(&b).replace("\r\n", "\n");
        assert_eq!(
            norm(std::fs::read(dir.join(n)).unwrap()),
            norm(std::fs::read(golden.join(n)).unwrap()),
            "{n}"
        );
    }
}

/// What the fixture comes to by default: `covered/<file>`, written by the
/// build before `--leave-out-covered` existed (#931).
const COVERED: [(&str, &[&str]); 6] = [
    ("plain.svg", &["--format", "svg"]),
    ("plain.pdf", &["--format", "pdf", "--no-compress"]),
    ("plain.dxf", &["--format", "dxf"]),
    ("lightburn.svg", &["--profile", "lightburn"]),
    ("generic-dxf.dxf", &["--profile", "generic-dxf"]),
    (
        "machine.pdf",
        &[
            "--profile-file",
            "covered-pdf-profile.json",
            "--no-compress",
        ],
    ),
];

fn export_covered(name: &str, choice: &[&str], more: &[&str]) -> (Vec<u8>, Output) {
    let out_path = scratch(&format!("covered-{}-{name}", more.len()));
    let f = fixture("covered.locus");
    let choice: Vec<_> = choice
        .iter()
        .map(|c| {
            if c.ends_with(".json") {
                fixture(c).into_os_string()
            } else {
                c.into()
            }
        })
        .collect();
    let mut args = vec![s("export"), f.as_os_str()];
    args.extend(choice.iter().map(|c| c.as_os_str()));
    args.extend(more.iter().map(|m| s(m)));
    args.extend([s("--out"), out_path.as_os_str()]);
    let out = cli(&args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (std::fs::read(&out_path).unwrap(), out)
}

/// What the Export window writes with its box ticked.
fn window_writes(name: &str) -> Vec<u8> {
    let text = std::fs::read_to_string(fixture("covered.locus")).unwrap();
    let doc = locus_doc::file::load(&text).unwrap();
    let format = name.rsplit('.').next().unwrap();
    let profile = match name {
        "lightburn.svg" => locus_export::profile::find("lightburn", &[]),
        "generic-dxf.dxf" => locus_export::profile::find("generic-dxf", &[]),
        "machine.pdf" => Some(
            locus_export::MachineProfile::from_json(
                &std::fs::read_to_string(fixture("covered-pdf-profile.json")).unwrap(),
            )
            .unwrap(),
        ),
        _ => None,
    };
    let prepared = locus_export::prepare_export(
        &doc,
        false,
        profile.as_ref(),
        locus_export::GradientsAs::Gradient,
        locus_export::leave_out_for(format, profile.as_ref(), true),
    );
    let registry = locus_export::Registry::builtin();
    registry
        .get(format)
        .unwrap()
        .export(&prepared.model)
        .unwrap()
        .bytes
}

/// #931: without the flag every file is as it was.
#[test]
fn covered_lines_stay_in_the_file_by_default() {
    for (name, choice) in COVERED {
        let (got, out) = export_covered(name, choice, &[]);
        assert_eq!(
            got,
            std::fs::read(fixture("covered").join(name)).unwrap(),
            "{name}"
        );
        assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{name}");
    }
}

/// #931: the flag trims what the window trims, and says how many lines on
/// stderr.
#[test]
fn leave_out_covered_writes_what_the_window_writes() {
    for (name, choice) in COVERED {
        let (got, out) = export_covered(name, choice, &["--leave-out-covered"]);
        assert_eq!(got, window_writes(name), "{name}");
        assert_ne!(
            got,
            std::fs::read(fixture("covered").join(name)).unwrap(),
            "{name}"
        );
        assert!(out.stdout.is_empty(), "{name}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "left out the covered parts of 2 line(s)\n",
            "{name}"
        );
    }
}

/// A compressed PDF's streams inflated in place, up to its cross-reference
/// table: what the same export writes uncompressed (#1045).
fn inflated(file: &[u8]) -> Vec<u8> {
    let find = |from: usize, what: &[u8]| {
        file[from..]
            .windows(what.len())
            .position(|w| w == what)
            .map(|at| from + at)
    };
    let mark = b"/Filter /FlateDecode /Length ";
    let (mut out, mut from) = (Vec::new(), 0);
    while let Some(at) = find(from, mark) {
        let start = find(at, b"\nstream\n").unwrap() + 8;
        let digits = file[at + mark.len()..]
            .iter()
            .take_while(|b| b.is_ascii_digit());
        let length = digits.fold(0, |n, d| n * 10 + usize::from(d - b'0'));
        let data = &file[start..start + length];
        let data = miniz_oxide::inflate::decompress_to_vec_zlib(data).unwrap();
        out.extend_from_slice(&file[from..at]);
        out.extend(format!("/Length {} >>\nstream\n", data.len()).bytes());
        out.extend(data);
        out.extend_from_slice(b"endstream");
        from = start + length + b"\nendstream".len();
    }
    out.extend_from_slice(&file[from..]);
    before_xref(&out)
}

fn before_xref(file: &[u8]) -> Vec<u8> {
    let at = file.windows(6).rposition(|w| w == b"\nxref\n").unwrap();
    file[..at].to_vec()
}

/// #1045: a PDF is compressed unless `--no-compress`, and inflates to the
/// golden file's content.
#[test]
fn a_pdf_from_the_cli_is_compressed_by_default() {
    let golden = std::fs::read(fixture("covered").join("plain.pdf")).unwrap();
    let (small, _) = export_covered("plain.pdf", &["--format", "pdf"], &[]);
    assert!(small.len() < golden.len());
    assert_eq!(inflated(&small), before_xref(&golden));
}
