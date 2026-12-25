// SPDX-License-Identifier: AGPL-3.0-or-later

//! Helpers for tests that run egui passes by hand.

/// egui 0.37 panics when a pass's output is dropped with texture changes
/// nobody applied (the first pass always has the font atlas). A test has no
/// renderer to give them to, so it clears them.
pub(crate) trait Cleared {
    fn cleared(self) -> Self;
}

impl Cleared for egui::FullOutput {
    fn cleared(mut self) -> Self {
        self.textures_delta.clear();
        self
    }
}

/// The narrowest a pane's contents get: the dock stops at 175 pt, less its
/// margins.
pub(crate) const NARROWEST: f32 = 150.0;

/// Every text `add` draws in a pane [`NARROWEST`] wide: the words, where
/// they end and how many rows they take.
pub(crate) fn narrow_texts(mut add: impl FnMut(&mut egui::Ui)) -> Vec<(String, f32, usize)> {
    let ctx = egui::Context::default();
    let mut texts = Vec::new();
    for _ in 0..3 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(NARROWEST, 1600.0),
            )),
            ..egui::RawInput::default()
        };
        let out = ctx.run_ui(input, &mut add).cleared();
        texts = texts_of(&out.shapes);
    }
    texts
}

pub(crate) fn texts_of(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, f32, usize)> {
    shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((
                t.galley.text().to_owned(),
                t.pos.x + t.galley.rect.right(),
                t.galley.rows.len(),
            )),
            _ => None,
        })
        .collect()
}

/// Each of `wanted` is drawn on one row and ends inside the narrow pane.
pub(crate) fn assert_whole(texts: &[(String, f32, usize)], wanted: &[&str]) {
    for w in wanted {
        let found: Vec<_> = texts.iter().filter(|t| t.0 == *w).collect();
        assert!(!found.is_empty(), "no {w} in {texts:?}");
        for (_, right, rows) in found {
            assert!(
                *right <= NARROWEST && *rows == 1,
                "{w}: ends at {right} pt, {rows} rows"
            );
        }
    }
}
