// SPDX-License-Identifier: AGPL-3.0-or-later

//! Brush files and the bundled starter brushes (#435, ADR 0019 decision 1).
//! A `.locusbrush` file is JSON: `{ "locusbrush": 1, "brushes": [...] }`,
//! whose number is that of the newest kind of brush in it. It
//! is untrusted input: the size is checked before parsing, the count and
//! every number after, and nothing panics.

use locus_geom::Vec2;
use locus_stroke::{
    ArtColour, ArtFit, ArtSeg, ArtShape, Artwork, Brush, BrushKind, PatternFit, Span, Variation,
};
use serde::{Deserialize, Serialize};

/// Largest `.locusbrush` file read.
pub const MAX_BRUSH_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Most brushes in one file, and in a user's library (as in a document).
pub const MAX_LIBRARY_BRUSHES: usize = locus_doc::brush::MAX_BRUSHES;
/// The newest file version read.
const VERSION: u32 = 5;

/// The file version that first had a kind of brush: what a file with it is
/// written as, so an older build says it is too old rather than that the
/// file is broken.
fn since(kind: &BrushKind) -> u32 {
    match kind {
        // Taper, tile distance and mirroring, scatter side (#625): an older
        // build would drop them silently.
        BrushKind::Art { taper, .. } if !taper.is_off() => 5,
        BrushKind::Pattern { offset, mirror, .. } if *offset != 0.0 || *mirror => 5,
        BrushKind::Scatter { side, .. } if *side != locus_stroke::ScatterSide::On => 5,
        BrushKind::Calligraphic { .. } | BrushKind::Art { .. } => 1,
        BrushKind::Pattern { .. } => 2,
        // Colour jitter (#622): an older build would drop it silently.
        BrushKind::Scatter { .. } if kind.jitter().is_some() => 4,
        BrushKind::Scatter { .. } => 3,
    }
}

/// Why a brush file was refused. Never names the file or its content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BrushFileError {
    #[error("the brush file is too large")]
    TooLarge,
    #[error("this is not a Locus brush file")]
    NotABrushFile,
    #[error("the brush file was made by a newer version of Locus")]
    TooNew,
    #[error("the brush file has too many brushes")]
    TooMany,
    #[error("the brush file has no brushes")]
    Empty,
    #[error("brush {0} in the file is not valid")]
    BadBrush(usize),
}

#[derive(Serialize, Deserialize)]
struct File {
    locusbrush: u32,
    brushes: Vec<Brush>,
}

/// The version alone, so a newer file is told apart from a broken one.
#[derive(Deserialize)]
struct Header {
    locusbrush: u32,
}

/// Reads a `.locusbrush` file.
///
/// # Errors
/// [`BrushFileError`] for anything too large, malformed or out of range.
pub fn parse(text: &str) -> Result<Vec<Brush>, BrushFileError> {
    if text.len() > MAX_BRUSH_FILE_BYTES {
        return Err(BrushFileError::TooLarge);
    }
    let h: Header = serde_json::from_str(text).map_err(|_| BrushFileError::NotABrushFile)?;
    match h.locusbrush {
        0 => return Err(BrushFileError::NotABrushFile),
        v if v > VERSION => return Err(BrushFileError::TooNew),
        _ => {}
    }
    let f: File = serde_json::from_str(text).map_err(|_| BrushFileError::NotABrushFile)?;
    if f.brushes.is_empty() {
        return Err(BrushFileError::Empty);
    }
    if f.brushes.len() > MAX_LIBRARY_BRUSHES {
        return Err(BrushFileError::TooMany);
    }
    if let Some(i) = f.brushes.iter().position(|b| b.validate().is_err()) {
        return Err(BrushFileError::BadBrush(i + 1));
    }
    Ok(f.brushes)
}

/// Writes a `.locusbrush` file.
///
/// # Errors
/// [`BrushFileError`] for no brushes, too many, or one that isn't valid.
pub fn write(brushes: &[Brush]) -> Result<String, BrushFileError> {
    if brushes.is_empty() {
        return Err(BrushFileError::Empty);
    }
    if brushes.len() > MAX_LIBRARY_BRUSHES {
        return Err(BrushFileError::TooMany);
    }
    if let Some(i) = brushes.iter().position(|b| b.validate().is_err()) {
        return Err(BrushFileError::BadBrush(i + 1));
    }
    serde_json::to_string_pretty(&File {
        locusbrush: brushes.iter().map(|b| since(&b.kind)).max().unwrap_or(1),
        brushes: brushes.to_vec(),
    })
    .map_err(|_| BrushFileError::NotABrushFile)
}

/// Built-in brushes' uids are below this; library brushes' are above.
const FIRST_USER_UID: u64 = 1000;

/// The bundled starter brushes: read-only in the library.
#[must_use]
pub fn starters() -> Vec<Brush> {
    let nib = |uid, name: &str, degrees: f64, roundness, size| Brush {
        name: name.to_owned(),
        uid,
        kind: BrushKind::Calligraphic {
            angle: degrees.to_radians(),
            roundness,
            size,
            variation: Variation::Fixed,
        },
    };
    let art = |uid, name: &str, art, start_len, end_len| Brush {
        name: name.to_owned(),
        uid,
        kind: BrushKind::Art {
            taper: Default::default(),
            art,
            fit: ArtFit::Stretch,
            start_len,
            end_len,
            colour: ArtColour::Keep,
        },
    };
    let pattern = |uid, name: &str, side, corner: Option<Artwork>| Brush {
        name: name.to_owned(),
        uid,
        kind: BrushKind::Pattern {
            mirror: false,
            offset: 0.0,
            side,
            outer: corner.clone(),
            inner: corner,
            start: None,
            end: None,
            fit: PatternFit::Stretch,
            spacing: 0.0,
            colour: ArtColour::Keep,
        },
    };
    let span = |min, max| Span { min, max };
    let scatter = |uid, name: &str, art, n: [Span; 4], along| {
        let [size, spacing, offset, rotation] = n;
        Brush {
            name: name.to_owned(),
            uid,
            kind: BrushKind::Scatter {
                side: Default::default(),
                art,
                size,
                spacing,
                offset,
                rotation: span(rotation.min.to_radians(), rotation.max.to_radians()),
                along,
                colour: ArtColour::Keep,
                jitter: locus_stroke::ColourJitter::Off,
                max_colours: locus_stroke::DEFAULT_MAX_COLOURS,
            },
        }
    };
    let one = Span::fixed(1.0);
    let none = Span::fixed(0.0);
    vec![
        nib(1, "Broad nib 45°", 45.0, 0.1, 3.0),
        nib(2, "Italic nib 30°", 30.0, 0.15, 1.5),
        nib(3, "Flat marker", 0.0, 0.0, 5.0),
        nib(4, "Quill", 55.0, 0.35, 1.0),
        nib(5, "Round pen", 0.0, 1.0, 1.0),
        art(6, "Arrow", arrow(), 0.0, 5.0),
        art(7, "Leaf", leaf(), 0.0, 0.0),
        pattern(8, "Rope", rope(), None),
        pattern(9, "Chain", chain(), None),
        pattern(10, "Stitch", stitch(), None),
        pattern(11, "Frame", frame_side(), Some(frame_corner())),
        scatter(12, "Dots", dot(), [one, Span::fixed(2.0), none, none], true),
        scatter(
            13,
            "Leaves",
            small_leaf(),
            [
                span(0.6, 1.2),
                span(1.5, 3.0),
                span(-1.5, 1.5),
                span(-70.0, 70.0),
            ],
            true,
        ),
        scatter(
            14,
            "Spatter",
            dot(),
            [span(0.2, 1.4), span(0.3, 1.0), span(-2.5, 2.5), none],
            true,
        ),
        // #688: nibs whose size follows a pen's pressure, so the Brushes
        // panel shows a pen brush without making one first. A stroke with no
        // pressure (a mouse) draws them at their plain size.
        pressure_nib(15, "Pressure pen", 0.0, 1.0, 1.0),
        pressure_nib(16, "Pressure calligraphy 45°", 45.0, 0.3, 2.0),
    ]
}

/// A calligraphic nib that varies by pen pressure.
fn pressure_nib(uid: u64, name: &str, degrees: f64, roundness: f64, size: f64) -> Brush {
    Brush {
        name: name.to_owned(),
        uid,
        kind: BrushKind::Calligraphic {
            angle: degrees.to_radians(),
            roundness,
            size,
            variation: Variation::Pressure { amount: 0.8 },
        },
    }
}

/// A filled shape in the stroke's colour.
fn filled(loops: Vec<Vec<ArtSeg>>) -> ArtShape {
    ArtShape {
        loops,
        closed: true,
        width: None,
        colour: None,
    }
}

fn polygon(p: &[(f64, f64)]) -> Vec<ArtSeg> {
    (0..p.len())
        .map(|i| {
            let (a, b) = (p[i], p[(i + 1) % p.len()]);
            ArtSeg::Line {
                a: Vec2::new(a.0, a.1),
                b: Vec2::new(b.0, b.1),
            }
        })
        .collect()
}

/// A shaft 1 mm wide with a head 5 mm long, kept unstretched.
fn arrow() -> Artwork {
    Artwork {
        length: 20.0,
        shapes: vec![filled(vec![polygon(&[
            (0.0, -0.5),
            (15.0, -0.5),
            (15.0, -2.0),
            (20.0, 0.0),
            (15.0, 2.0),
            (15.0, 0.5),
            (0.0, 0.5),
        ])])],
    }
}

/// A pointed leaf, 4 mm at its widest.
fn leaf() -> Artwork {
    let (a, b) = (Vec2::ZERO, Vec2::new(20.0, 0.0));
    let side = |p0, y: f64, p1, x0: f64, x1: f64| ArtSeg::Cubic {
        p0,
        c0: Vec2::new(x0, y),
        c1: Vec2::new(x1, y),
        p1,
    };
    Artwork {
        length: 20.0,
        shapes: vec![filled(vec![vec![
            side(a, -2.7, b, 5.0, 12.0),
            side(b, 2.7, a, 12.0, 5.0),
        ]])],
    }
}

/// A path stroked `width` wide in the stroke's colour.
fn stroked(path: Vec<ArtSeg>, closed: bool, width: f64) -> ArtShape {
    ArtShape {
        loops: vec![path],
        closed,
        width: Some(width),
        colour: None,
    }
}

fn line(a: (f64, f64), b: (f64, f64)) -> ArtSeg {
    ArtSeg::Line {
        a: Vec2::new(a.0, a.1),
        b: Vec2::new(b.0, b.1),
    }
}

/// Two edges and a strand across, 3 mm a turn.
fn rope() -> Artwork {
    let strand = ArtSeg::Cubic {
        p0: Vec2::new(0.2, -1.0),
        c0: Vec2::new(1.7, -1.0),
        c1: Vec2::new(1.3, 1.0),
        p1: Vec2::new(2.8, 1.0),
    };
    Artwork {
        length: 3.0,
        shapes: vec![
            stroked(vec![line((0.0, 1.0), (3.0, 1.0))], false, 0.3),
            stroked(vec![line((0.0, -1.0), (3.0, -1.0))], false, 0.3),
            stroked(vec![strand], false, 0.3),
        ],
    }
}

/// A link seen from the front, between halves of links seen edge on.
fn chain() -> Artwork {
    let end = |x: f64, start: f64| ArtSeg::Arc {
        center: Vec2::new(x, 0.0),
        radius: 1.0,
        start,
        sweep: core::f64::consts::PI,
    };
    let q = core::f64::consts::FRAC_PI_2;
    Artwork {
        length: 5.0,
        shapes: vec![
            stroked(
                vec![
                    line((1.8, -1.0), (3.2, -1.0)),
                    end(3.2, -q),
                    line((3.2, 1.0), (1.8, 1.0)),
                    end(1.8, q),
                ],
                true,
                0.5,
            ),
            stroked(vec![line((0.0, 0.0), (1.2, 0.0))], false, 0.5),
            stroked(vec![line((3.8, 0.0), (5.0, 0.0))], false, 0.5),
        ],
    }
}

/// A stitch 3 mm long in every 4.
fn stitch() -> Artwork {
    Artwork {
        length: 4.0,
        shapes: vec![stroked(vec![line((0.5, 0.0), (3.5, 0.0))], false, 0.6)],
    }
}

/// A dot 1 mm across.
fn dot() -> Artwork {
    Artwork {
        length: 1.0,
        shapes: vec![filled(vec![vec![ArtSeg::Arc {
            center: Vec2::new(0.5, 0.0),
            radius: 0.5,
            start: 0.0,
            sweep: core::f64::consts::TAU,
        }]])],
    }
}

/// A pointed leaf 5 mm long.
fn small_leaf() -> Artwork {
    let mut a = leaf();
    a.length = 5.0;
    for s in a.shapes.iter_mut().flat_map(|s| &mut s.loops).flatten() {
        *s = s.placed(0.25, (false, false), 0.0, Vec2::ZERO);
    }
    a
}

/// A double line.
fn frame_side() -> Artwork {
    let edge = |y| stroked(vec![line((0.0, y), (4.0, y))], false, 0.3);
    Artwork {
        length: 4.0,
        shapes: vec![edge(0.8), edge(-0.8)],
    }
}

/// A ring with a dot, for the corners.
fn frame_corner() -> Artwork {
    let circle = |radius| {
        vec![ArtSeg::Arc {
            center: Vec2::new(1.5, 0.0),
            radius,
            start: 0.0,
            sweep: core::f64::consts::TAU,
        }]
    };
    Artwork {
        length: 3.0,
        shapes: vec![stroked(circle(1.5), true, 0.3), filled(vec![circle(0.5)])],
    }
}

/// Is `uid` a bundled brush?
#[must_use]
pub fn is_starter(uid: u64) -> bool {
    starters().iter().any(|b| b.uid == uid)
}

/// The uid for a brush joining `library`: above every bundled one and unused.
#[must_use]
pub fn next_uid(library: &[Brush]) -> u64 {
    library
        .iter()
        .map(|b| b.uid)
        .filter(|u| *u < u64::MAX / 2)
        .max()
        .map_or(FIRST_USER_UID, |m| m.saturating_add(1).max(FIRST_USER_UID))
}

/// Adds `brushes` to a library, each with a uid of its own, up to
/// [`MAX_LIBRARY_BRUSHES`]. Returns how many were added. One that is already
/// there (same name and definition) is not added twice.
pub fn add_to_library(library: &mut Vec<Brush>, brushes: &[Brush]) -> usize {
    let mut added = 0;
    for b in brushes {
        let same = |x: &Brush| x.name == b.name && x.kind == b.kind;
        if library.iter().any(same) || library.len() >= MAX_LIBRARY_BRUSHES {
            continue;
        }
        library.push(Brush {
            uid: next_uid(library),
            ..b.clone()
        });
        added += 1;
    }
    added
}

/// Keeps what is valid of a stored library: it lives in user settings, which
/// can be hand-edited, so it is untrusted like an imported file. Invalid
/// brushes, bundled or repeated uids and any past the limit are dropped.
#[must_use]
pub fn clean_library(raw: Vec<Brush>) -> Vec<Brush> {
    let mut out: Vec<Brush> = Vec::new();
    for b in raw {
        if out.len() < MAX_LIBRARY_BRUSHES
            && b.validate().is_ok()
            && b.uid >= FIRST_USER_UID
            && !out.iter().any(|x| x.uid == b.uid)
        {
            out.push(b);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn files_round_trip() {
        let text = write(&starters()).unwrap();
        assert!(text.contains("\"locusbrush\": 3"));
        assert_eq!(parse(&text).unwrap(), starters());
        // Without newer kinds an older build reads it.
        let old = write(&starters()[..7]).unwrap();
        assert!(old.contains("\"locusbrush\": 1"));
        // Deterministic (SPEC §10).
        assert_eq!(write(&parse(&text).unwrap()).unwrap(), text);
    }

    /// #625: the new settings are version 5; a brush without them keeps
    /// the version it had.
    #[test]
    fn the_new_settings_are_version_5() {
        let mut b = starters()
            .into_iter()
            .find(|b| matches!(b.kind, BrushKind::Scatter { .. }))
            .unwrap();
        assert!(since(&b.kind) < 5);
        if let BrushKind::Scatter { side, .. } = &mut b.kind {
            *side = locus_stroke::ScatterSide::Left;
        }
        assert_eq!(since(&b.kind), 5);
    }

    /// #622: a brush with colour jitter is written as version 4, so an
    /// older build says the file is too new rather than drop its jitter.
    #[test]
    fn colour_jitter_is_version_4() {
        let mut b = starters()
            .into_iter()
            .find(|b| matches!(b.kind, BrushKind::Scatter { .. }))
            .unwrap();
        let BrushKind::Scatter { jitter, .. } = &mut b.kind else {
            unreachable!()
        };
        *jitter = locus_stroke::ColourJitter::Random {
            hue: 40.0,
            saturation: 0.1,
            lightness: 0.2,
            any: false,
            each: locus_stroke::JitterEach::One,
        };
        let text = write(std::slice::from_ref(&b)).unwrap();
        assert!(text.contains("\"locusbrush\": 4"), "{text}");
        assert_eq!(parse(&text).unwrap(), vec![b]);
        let bad = text.replace("\"hue\": 40.0", "\"hue\": 400.0");
        assert_ne!(bad, text);
        assert_eq!(parse(&bad), Err(BrushFileError::BadBrush(1)));
    }

    #[test]
    fn hostile_files_are_refused_not_panicked_on() {
        use BrushFileError as E;
        let good = write(&starters()).unwrap();
        let cases: Vec<(String, E)> = vec![
            (String::new(), E::NotABrushFile),
            ("null".to_owned(), E::NotABrushFile),
            ("[]".to_owned(), E::NotABrushFile),
            ("{}".to_owned(), E::NotABrushFile),
            ("[".repeat(100_000), E::NotABrushFile),
            ("{\"locusbrush\":1,\"brushes\":[]}".to_owned(), E::Empty),
            (
                "{\"locusbrush\":1,\"brushes\":7}".to_owned(),
                E::NotABrushFile,
            ),
            (
                good.replace("\"locusbrush\": 3", "\"locusbrush\": 6"),
                E::TooNew,
            ),
            (
                good.replace("\"locusbrush\": 3", "\"locusbrush\": 0"),
                E::NotABrushFile,
            ),
            (
                good.replace("\"locusbrush\": 3", "\"locusbrush\": -1"),
                E::NotABrushFile,
            ),
            (
                good.replacen("\"size\": 3.0", "\"size\": 1e308", 1),
                E::BadBrush(1),
            ),
            (
                good.replacen("\"size\": 3.0", "\"size\": -3.0", 1),
                E::BadBrush(1),
            ),
            (
                good.replacen("\"roundness\": 0.1", "\"roundness\": 9", 1),
                E::BadBrush(1),
            ),
            (
                good.replacen("Broad nib 45°", &"x".repeat(5000), 1),
                E::BadBrush(1),
            ),
            (
                good.replacen("Calligraphic", "Unknown", 1),
                E::NotABrushFile,
            ),
            (" ".repeat(MAX_BRUSH_FILE_BYTES + 1), E::TooLarge),
        ];
        for (text, want) in cases {
            let head: String = text.chars().take(80).collect();
            assert_eq!(parse(&text), Err(want), "{head}");
        }
        let many = vec![starters()[0].clone(); MAX_LIBRARY_BRUSHES + 1];
        assert_eq!(write(&many), Err(E::TooMany));
        let raw = serde_json::to_string(&File {
            locusbrush: 1,
            brushes: many,
        })
        .unwrap();
        assert_eq!(parse(&raw), Err(E::TooMany));
    }

    #[test]
    fn starters_are_valid_with_their_own_uids() {
        let s = starters();
        for (i, b) in s.iter().enumerate() {
            assert!(b.validate().is_ok(), "{}", b.name);
            assert!(is_starter(b.uid));
            assert!(s.iter().skip(i + 1).all(|x| x.uid != b.uid));
        }
        assert!(!is_starter(0) && !is_starter(FIRST_USER_UID));
    }

    #[test]
    fn a_library_gives_every_brush_its_own_uid_once() {
        let mut lib = Vec::new();
        let n = starters().len();
        assert_eq!(add_to_library(&mut lib, &starters()), n);
        assert_eq!(add_to_library(&mut lib, &starters()), 0, "not twice");
        let mut uids: Vec<u64> = lib.iter().map(|b| b.uid).collect();
        uids.dedup();
        assert_eq!(uids.len(), n);
        assert!(uids.iter().all(|u| *u >= FIRST_USER_UID));
        // A hostile uid near the top doesn't overflow the next one.
        lib[0].uid = u64::MAX;
        assert!(next_uid(&lib) < u64::MAX / 2 && next_uid(&lib) >= FIRST_USER_UID);
        // Stored libraries are cleaned.
        let mut bad = lib.clone();
        bad[1].uid = bad[2].uid;
        bad[3].uid = 1;
        bad[4].name = "x".repeat(5000);
        assert_eq!(clean_library(bad).len(), n - 3);
    }
}
