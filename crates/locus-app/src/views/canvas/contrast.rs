// SPDX-License-Identifier: AGPL-3.0-or-later
//! The canvas's own colours against the canvas (#642, WCAG 1.4.11): every
//! colour the app draws there by itself, in each theme, with a margin over
//! the 3:1 limit so blending and rounding cannot take one under it. The
//! user's layer and object colours are theirs and are not held to this.

use super::regions::Tints;
use crate::render::Palette;
use egui::Color32;

/// WCAG 2.x contrast ratio of two sRGB colours.
fn contrast(a: Color32, b: Color32) -> f64 {
    let lum = |c: Color32| {
        let f = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.039_28 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[test]
fn every_canvas_colour_clears_the_limit_with_a_margin_in_every_theme() {
    let mut low = Vec::new();
    for (dark, high) in [(false, false), (true, false), (false, true), (true, true)] {
        // 3:1 plus a margin; 4.7:1 in high contrast.
        let want = if high { 4.7 } else { 3.2 };
        let p = Palette::with(dark, high);
        let t = Tints::with(dark, high);
        let named = [
            ("free", p.free),
            ("constrained", p.constrained),
            ("construction", p.construction),
            ("hover", p.hover),
            ("selected", p.selected),
            ("dim", p.dim),
            ("dim_driven", p.dim_driven),
            ("conflict", p.conflict),
            ("glyph_line", p.glyph_line),
            ("window", p.window),
            ("crossing", p.crossing),
            ("axis_x", p.axis_x),
            ("axis_y", p.axis_y),
            ("tint hover", t.hover),
            ("tint selected", t.selected),
            ("tint target", t.target),
            ("tint tool", t.tool),
            ("tint result", t.result),
        ];
        for (name, c) in named {
            let r = contrast(c, p.background);
            if r < want {
                low.push(format!(
                    "{name} {r:.2} (dark {dark}, high {high}, want {want})"
                ));
            }
        }
        // Text in a constraint badge is text: 4.5:1 on its badge.
        let r = contrast(p.glyph_text, p.glyph_fill);
        if r < 4.5 {
            low.push(format!("glyph_text {r:.2} (dark {dark}, high {high})"));
        }
    }
    assert!(low.is_empty(), "too faint on the canvas: {low:#?}");
}

/// #878: a ringed piece shows on any fill the user picks: the fill stands
/// apart from the line or from the casing between them.
#[test]
fn a_ringed_piece_shows_on_any_fill() {
    let fills = [
        ("red", Color32::from_rgb(255, 0, 0)),
        ("blue", Color32::from_rgb(0, 0, 255)),
        ("yellow", Color32::from_rgb(255, 255, 0)),
        ("black", Color32::BLACK),
        ("white", Color32::WHITE),
    ];
    let mut low = Vec::new();
    for (dark, high) in [(false, false), (true, false), (false, true), (true, true)] {
        let back = Palette::with(dark, high).background;
        let t = Tints::with(dark, high);
        for (state, line) in [("hover", t.hover), ("selected", t.selected)] {
            for (name, fill) in fills {
                // The casing stands apart from the line (held above).
                if contrast(line, fill) < 3.0 && contrast(back, fill) < 3.0 {
                    low.push(format!("{state} on {name} (dark {dark}, high {high})"));
                }
            }
        }
    }
    assert!(low.is_empty(), "lost in the fill: {low:#?}");
}

#[test]
fn high_contrast_goes_to_pure_black_and_white() {
    assert_eq!(Palette::with(false, true).background, Color32::WHITE);
    assert_eq!(Palette::with(true, true).background, Color32::BLACK);
    assert_ne!(Palette::with(false, false).background, Color32::WHITE);
}
