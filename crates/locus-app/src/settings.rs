// SPDX-License-Identifier: AGPL-3.0-or-later
//! User settings (#65): display units, theme, auto-constraint toggle.
//!
//! Persisted through eframe's storage, which is the platform config dir on
//! desktop and `localStorage` on the web. A missing, truncated or hand-edited
//! value must never crash the app, so every load falls back to defaults.
//! Settings hold no document content (CLAUDE.md, logging rules).

use serde::{Deserialize, Serialize};

pub const SETTINGS_KEY: &str = "locus.settings.v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Units {
    #[default]
    Mm,
    Inch,
}

impl Units {
    pub const ALL: [Units; 2] = [Units::Mm, Units::Inch];

    pub fn label(self) -> &'static str {
        match self {
            Units::Mm => "mm",
            Units::Inch => "in",
        }
    }

    /// Format a length held in millimetres (SPEC §4) for display.
    pub fn format_len(self, mm: f64) -> String {
        match self {
            Units::Mm => format!("{mm:.3} mm"),
            Units::Inch => format!("{:.4} in", mm / 25.4),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Theme::System => "System",
            Theme::Light => "Light",
            Theme::Dark => "Dark",
        }
    }

    pub fn preference(self) -> egui::ThemePreference {
        match self {
            Theme::System => egui::ThemePreference::System,
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub units: Units,
    pub theme: Theme,
    /// Infer coincident / horizontal / vertical constraints while drawing (§5).
    pub auto_constrain: bool,
    /// User machine profiles (SPEC §7, #236, #286); presets are compiled
    /// in. Read leniently: a bad stored profile is dropped on its own
    /// rather than resetting every setting.
    #[serde(deserialize_with = "lenient_profiles")]
    pub profiles: Vec<locus_export::MachineProfile>,
    /// The user's brush library (#435); bundled starters are compiled in.
    /// Read leniently, as the profiles are.
    #[serde(deserialize_with = "lenient_brushes")]
    pub brushes: Vec<locus_doc::Brush>,
    /// Grid, snaps and display toggles (M5 design §2.4): per user, shared
    /// by the navigation bar, the View menu and the sketch palette.
    pub display: Display,
    /// Expand to geometry's tolerance, mm (#428; owner decision 2026-11-24:
    /// 0.01 mm keeps expanded outlines editable). Export always uses
    /// `EXPORT_TOL`.
    #[serde(default = "default_expand_tol")]
    pub expand_tol: f64,
    /// The user's gradient presets (#436), until the user library (#435)
    /// exists. Read leniently, like the profiles.
    #[serde(default, deserialize_with = "lenient_presets")]
    pub gradient_presets: Vec<GradientPreset>,
    /// How layer blending is drawn on the canvas (#565). A value this
    /// version doesn't know is the default.
    #[serde(default, deserialize_with = "lenient_renderer")]
    pub blend_renderer: BlendRenderer,
    /// Drawing preferences (Preferences ▸ Drawing, #662).
    pub drawing: Drawing,
}

/// Drawing preferences (Preferences ▸ Drawing, #662).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Drawing {
    /// A click near a chain's first point closes the shape on it, even
    /// where another snap (the grid, a curve) is nearer.
    pub close_near_start: bool,
    /// How near, in screen points.
    pub close_pt: f32,
}

impl Drawing {
    /// The close distance's range and default, in screen points (#662).
    pub const CLOSE_PT: std::ops::RangeInclusive<f32> = 6.0..=40.0;
    pub const DEFAULT_CLOSE_PT: f32 = 12.0;

    /// The close distance in screen points when the option is on. A
    /// hand-edited value out of range is brought back into it.
    #[must_use]
    pub fn close_distance_pt(self) -> Option<f64> {
        let pt = if self.close_pt.is_finite() {
            self.close_pt
                .clamp(*Self::CLOSE_PT.start(), *Self::CLOSE_PT.end())
        } else {
            Self::DEFAULT_CLOSE_PT
        };
        self.close_near_start.then_some(f64::from(pt))
    }
}

impl Default for Drawing {
    fn default() -> Self {
        // Off: nothing changes for existing users (#662).
        Self {
            close_near_start: false,
            close_pt: Self::DEFAULT_CLOSE_PT,
        }
    }
}

/// How blend modes and layer opacity are drawn on the canvas (#565).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlendRenderer {
    /// In software, by the code that writes a PNG.
    #[default]
    Raster,
    /// By the graphics card. Not built yet.
    Gpu,
}

impl BlendRenderer {
    pub const ALL: [BlendRenderer; 2] = [BlendRenderer::Raster, BlendRenderer::Gpu];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            BlendRenderer::Raster => "Raster preview",
            BlendRenderer::Gpu => "GPU blending",
        }
    }

    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            BlendRenderer::Raster => {
                "Drawn in software, matching PNG export. May redraw briefly while zooming"
            }
            BlendRenderer::Gpu => "Drawn by the graphics card, smooth while zooming",
        }
    }

    /// Why it can't be used here, if it can't.
    #[must_use]
    pub const fn unavailable(self) -> Option<&'static str> {
        match self {
            BlendRenderer::Raster => None,
            BlendRenderer::Gpu => Some("Not available yet: it needs a GPU trial first."),
        }
    }
}

fn lenient_renderer<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BlendRenderer, D::Error> {
    let v = serde_json::Value::deserialize(d).unwrap_or_default();
    Ok(serde_json::from_value(v).unwrap_or_default())
}

impl Settings {
    /// The renderer in use: the chosen one, or Raster where it can't be
    /// used.
    #[must_use]
    pub fn blending(&self) -> BlendRenderer {
        match self.blend_renderer.unavailable() {
            None => self.blend_renderer,
            Some(_) => BlendRenderer::Raster,
        }
    }
}

/// A gradient's colours, and its type when asked for, by name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GradientPreset {
    pub name: String,
    pub gradient: locus_doc::gradient::Gradient,
    /// Picking it sets the type too (#580); colours only otherwise.
    #[serde(default)]
    pub with_type: bool,
}

/// Most presets kept, and the longest name.
pub const MAX_GRADIENT_PRESETS: usize = 64;
pub const MAX_PRESET_NAME: usize = 40;

impl GradientPreset {
    fn valid(&self) -> bool {
        let n = self.name.chars().count();
        (1..=MAX_PRESET_NAME).contains(&n)
            && !self.name.chars().any(char::is_control)
            && self.gradient.validate().is_ok()
    }
}

fn lenient_presets<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<GradientPreset>, D::Error> {
    let raw = Vec::<serde_json::Value>::deserialize(d).unwrap_or_default();
    Ok(raw
        .into_iter()
        .filter_map(|v| serde_json::from_value::<GradientPreset>(v).ok())
        .filter(GradientPreset::valid)
        .take(MAX_GRADIENT_PRESETS)
        .collect())
}

impl Settings {
    /// Keep `gradient` as preset `name`, over one of that name. `false` for
    /// a name that can't be used, or when there are too many.
    pub fn keep_gradient(
        &mut self,
        name: &str,
        gradient: &locus_doc::gradient::Gradient,
        with_type: bool,
    ) -> bool {
        let p = GradientPreset {
            name: name.trim().to_owned(),
            gradient: gradient.clone(),
            with_type,
        };
        if !p.valid() {
            return false;
        }
        if let Some(q) = self.gradient_presets.iter_mut().find(|q| q.name == p.name) {
            *q = p;
            return true;
        }
        if self.gradient_presets.len() >= MAX_GRADIENT_PRESETS {
            return false;
        }
        self.gradient_presets.push(p);
        true
    }

    /// Rename preset `i`; `false` for a name that can't be used or is taken.
    pub fn rename_gradient(&mut self, i: usize, name: &str) -> bool {
        let name = name.trim();
        let taken = self
            .gradient_presets
            .iter()
            .enumerate()
            .any(|(k, p)| k != i && p.name == name);
        let Some(p) = self.gradient_presets.get_mut(i).filter(|_| !taken) else {
            return false;
        };
        let renamed = GradientPreset {
            name: name.to_owned(),
            ..p.clone()
        };
        let ok = renamed.valid();
        if ok {
            *p = renamed;
        }
        ok
    }
}

fn default_expand_tol() -> f64 {
    locus_doc::expand::DEFAULT_EXPAND_TOL
}

/// The view settings behind the navigation bar's Grid and snaps ▾ and
/// Display ▾ (M5 design §2.4, #328). Defaults follow the approved mockup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Display {
    pub grid: bool,
    /// Free picks land on the minor grid (the step shown in the status bar).
    pub snap_grid: bool,
    /// Picks snap onto points and curves.
    pub snap_geometry: bool,
    /// With `snap_geometry`: picks and drags also snap onto lines and curves
    /// (on the curve, its midpoint, an intersection, its extension). Off,
    /// only points snap (#647).
    pub snap_curves: bool,
    pub rulers: bool,
    pub construction: bool,
    pub dimensions: bool,
    /// Constraint symbols on the canvas (#329).
    pub constraints: bool,
    pub points: bool,
    /// Shade every closed profile (region), as Fusion does.
    pub profiles: bool,
    /// Fill regions with their objects' style fill, as exported (#338).
    pub fills: bool,
}

impl Default for Display {
    fn default() -> Self {
        Self {
            grid: true,
            snap_grid: true,
            snap_geometry: true,
            snap_curves: true,
            rulers: false,
            construction: true,
            dimensions: true,
            constraints: true,
            points: true,
            profiles: false,
            fills: true,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            units: Units::default(),
            theme: Theme::default(),
            auto_constrain: true,
            profiles: Vec::new(),
            brushes: Vec::new(),
            display: Display::default(),
            expand_tol: default_expand_tol(),
            gradient_presets: Vec::new(),
            blend_renderer: BlendRenderer::default(),
            drawing: Drawing::default(),
        }
    }
}

/// Most user profiles kept (and loaded).
pub const MAX_USER_PROFILES: usize = 64;

/// Each stored profile is validated as an imported one would be (they are
/// untrusted: settings files can be hand-edited). Invalid ones, built-in
/// ids, duplicates and any beyond [`MAX_USER_PROFILES`] are dropped.
fn lenient_profiles<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<locus_export::MachineProfile>, D::Error> {
    use locus_export::profile::is_builtin;
    let raw = match Vec::<serde_json::Value>::deserialize(d) {
        Ok(v) => v,
        Err(_) => {
            tracing::warn!("stored machine profiles unreadable, ignoring them");
            return Ok(Vec::new());
        }
    };
    let mut out: Vec<locus_export::MachineProfile> = Vec::new();
    for v in raw {
        let p = serde_json::from_value::<locus_export::MachineProfile>(v)
            .ok()
            .filter(|p| p.validate().is_ok());
        match p {
            Some(p) if !is_builtin(&p.id) && !out.iter().any(|q| q.id == p.id) => {
                if out.len() < MAX_USER_PROFILES {
                    out.push(p);
                }
            }
            _ => tracing::warn!("dropped an invalid stored machine profile"),
        }
    }
    Ok(out)
}

/// Stored brushes are untrusted too: each is read and checked on its own.
fn lenient_brushes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<locus_doc::Brush>, D::Error> {
    let Ok(raw) = Vec::<serde_json::Value>::deserialize(d) else {
        tracing::warn!("stored brushes unreadable, ignoring them");
        return Ok(Vec::new());
    };
    let n = raw.len();
    let out = locus_export::brushes::clean_library(
        raw.into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect(),
    );
    if out.len() != n {
        tracing::warn!("dropped an invalid stored brush");
    }
    Ok(out)
}

impl Settings {
    /// Parse stored settings; anything unreadable yields the defaults.
    pub fn from_json(s: &str) -> Self {
        serde_json::from_str(s).unwrap_or_else(|_| {
            tracing::warn!("settings unreadable, using defaults");
            Self::default()
        })
    }

    pub fn to_json(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }

    pub fn load(storage: Option<&dyn eframe::Storage>) -> Self {
        storage
            .and_then(|s| s.get_string(SETTINGS_KEY))
            .map(|s| Self::from_json(&s))
            .unwrap_or_default()
    }

    pub fn save(&self, storage: &mut dyn eframe::Storage) {
        if let Some(json) = self.to_json() {
            storage.set_string(SETTINGS_KEY, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let s = Settings {
            units: Units::Inch,
            theme: Theme::Dark,
            auto_constrain: false,
            // A user profile: a preset's id would be dropped on load.
            profiles: locus_export::profile::presets()
                .into_iter()
                .take(1)
                .map(|mut p| {
                    p.id = "mine".into();
                    p
                })
                .collect(),
            brushes: {
                let mut v = Vec::new();
                locus_export::brushes::add_to_library(&mut v, &locus_export::brushes::starters());
                v
            },
            display: Display {
                rulers: true,
                snap_grid: false,
                ..Display::default()
            },
            expand_tol: Default::default(),
            gradient_presets: Vec::new(),
            blend_renderer: BlendRenderer::default(),
            drawing: Drawing {
                close_near_start: true,
                close_pt: 20.0,
            },
        };
        assert_eq!(Settings::from_json(&s.to_json().unwrap_or_default()), s);
    }

    /// #662: off by default and in older settings; a hand-edited distance
    /// is brought back into range.
    #[test]
    fn close_near_start_is_off_by_default_and_bounded() {
        assert_eq!(Settings::default().drawing.close_distance_pt(), None);
        assert_eq!(
            Settings::from_json(r#"{"units":"Inch"}"#).drawing,
            Drawing::default()
        );
        for (pt, want) in [(2.0, 6.0), (100.0, 40.0), (f32::NAN, 12.0), (15.0, 15.0)] {
            let d = Drawing {
                close_near_start: true,
                close_pt: pt,
            };
            assert_eq!(d.close_distance_pt(), Some(want), "{pt}");
        }
    }

    /// A bad stored brush is dropped on its own (#435): the rest of the
    /// library and the settings stay.
    #[test]
    fn bad_stored_brushes_are_dropped_alone() {
        let mut s = Settings {
            units: Units::Inch,
            ..Settings::default()
        };
        locus_export::brushes::add_to_library(&mut s.brushes, &locus_export::brushes::starters());
        let json = s.to_json().unwrap_or_default();
        let bad = json.replacen("\"size\":3.0", "\"size\":-3.0", 1);
        assert_ne!(bad, json);
        let back = Settings::from_json(&bad);
        assert_eq!(back.brushes.len(), s.brushes.len() - 1);
        assert_eq!(back.units, Units::Inch);
        for v in ["7", "null", "[7, {}]"] {
            let s = Settings::from_json(&format!("{{\"units\":\"Inch\",\"brushes\":{v}}}"));
            assert!(s.brushes.is_empty(), "{v}");
            assert_eq!(s.units, Units::Inch, "{v}");
        }
    }

    #[test]
    fn corrupt_input_falls_back_to_defaults() {
        for bad in [
            "",
            "{",
            "null",
            "[1,2]",
            "{\"units\":\"Furlong\"}",
            "\u{0}\u{1}",
        ] {
            assert_eq!(Settings::from_json(bad), Settings::default(), "{bad:?}");
        }
    }

    #[test]
    fn a_bad_profile_is_dropped_alone() {
        let mut good = locus_export::profile::presets()[0].clone();
        good.id = "mine".into();
        let good = serde_json::to_value(&good).unwrap_or_default();
        let mut bad_bed = good.clone();
        bad_bed["id"] = "bed".into();
        bad_bed["bed"] =
            serde_json::json!({"width_mm": -5.0, "height_mm": 1.0, "origin": "TopLeft"});
        let preset = serde_json::to_value(&locus_export::profile::presets()[0]).unwrap_or_default();
        let json = serde_json::json!({
            "units": "Inch",
            "profiles": [good, {"id": 1}, bad_bed, preset, good, "junk"],
        });
        let s = Settings::from_json(&json.to_string());
        assert_eq!(s.units, Units::Inch, "other settings survive");
        assert_eq!(s.profiles.len(), 1);
        assert_eq!(s.profiles[0].id, "mine");
        // Not even a list: no profiles, settings kept.
        let s = Settings::from_json("{\"units\":\"Inch\",\"profiles\":7}");
        assert_eq!(s.units, Units::Inch);
        assert!(s.profiles.is_empty());
    }

    #[test]
    fn missing_fields_take_defaults() {
        let s = Settings::from_json("{\"theme\":\"Light\"}");
        assert_eq!(s.theme, Theme::Light);
        assert_eq!(s.units, Units::Mm);
        assert!(s.auto_constrain);
    }

    #[test]
    fn inch_formatting() {
        assert_eq!(Units::Inch.format_len(25.4), "1.0000 in");
        assert_eq!(Units::Mm.format_len(1.5), "1.500 mm");
    }

    /// #436: presets are stored by name, over an old one of that name, and a
    /// bad stored one is dropped on its own.
    #[test]
    fn gradient_presets_are_kept_and_read_leniently() {
        let mut s = Settings::default();
        let g = locus_doc::gradient::Gradient::linear_from([1, 2, 3]);
        assert!(s.keep_gradient(" Mine ", &g, false));
        let mut other = g.clone();
        other.rotate_with_shape = false;
        assert!(s.keep_gradient("Mine", &other, false));
        assert_eq!(s.gradient_presets.len(), 1);
        assert_eq!(s.gradient_presets[0].gradient, other);
        assert!(!s.keep_gradient("", &g, false) && !s.keep_gradient(&"x".repeat(99), &g, true));
        let mut v = serde_json::to_value(&s).unwrap_or_default();
        let back: Option<Settings> = serde_json::from_value(v.clone()).ok();
        assert_eq!(back.map(|b| b.gradient_presets), Some(s.gradient_presets));
        if let Some(a) = v["gradient_presets"].as_array_mut() {
            a.push(serde_json::json!({"name": "bad", "gradient": 3}));
        }
        let back: Option<Settings> = serde_json::from_value(v).ok();
        assert_eq!(back.map(|b| b.gradient_presets.len()), Some(1));
    }

    /// #565: a chosen renderer is stored; an unknown or unusable one falls
    /// back to Raster without losing the other settings.
    #[test]
    fn the_blend_renderer_is_read_leniently() {
        let s = Settings {
            blend_renderer: BlendRenderer::Gpu,
            auto_constrain: false,
            ..Settings::default()
        };
        assert_eq!(s.blending(), BlendRenderer::Raster);
        let mut v = serde_json::to_value(&s).unwrap_or_default();
        let back: Option<Settings> = serde_json::from_value(v.clone()).ok();
        assert_eq!(back.map(|b| b.blend_renderer), Some(BlendRenderer::Gpu));
        v["blend_renderer"] = serde_json::json!("Vulkan");
        let back: Option<Settings> = serde_json::from_value(v).ok();
        assert_eq!(
            back.map(|b| (b.blend_renderer, b.auto_constrain)),
            Some((BlendRenderer::Raster, false))
        );
    }
}
