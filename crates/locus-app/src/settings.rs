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

/// Whether the window's own motion (menus opening, panels easing, hover
/// fades, scroll easing) is turned off (#642 stage 4, WCAG 2.3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReduceMotion {
    /// What the system asks for. Only read, and only offered, in the browser
    /// (`prefers-reduced-motion`); desktop does not read the OS (#782).
    System,
    On,
    Off,
}

impl Default for ReduceMotion {
    fn default() -> Self {
        Self::CHOICES[0]
    }
}

impl ReduceMotion {
    /// The choices this target offers: no "System" where it would do nothing.
    #[cfg(target_arch = "wasm32")]
    pub const CHOICES: &'static [ReduceMotion] =
        &[ReduceMotion::System, ReduceMotion::Off, ReduceMotion::On];
    #[cfg(not(target_arch = "wasm32"))]
    pub const CHOICES: &'static [ReduceMotion] = &[ReduceMotion::Off, ReduceMotion::On];

    /// A saved choice this target does not offer (System, from a file made
    /// on the web) shows and acts as Off.
    #[must_use]
    pub fn offered(self) -> Self {
        if Self::CHOICES.contains(&self) {
            self
        } else {
            ReduceMotion::Off
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ReduceMotion::System => "System",
            ReduceMotion::On => "On",
            ReduceMotion::Off => "Off",
        }
    }

    /// Is motion reduced, given what the system asks for?
    #[must_use]
    pub fn reduced(self, system: bool) -> bool {
        match self {
            ReduceMotion::System => system,
            ReduceMotion::On => true,
            ReduceMotion::Off => false,
        }
    }
}

/// Normal or high-contrast colours (#642 stage 4, WCAG 1.4.6 and 1.4.11).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Contrast {
    /// What the system asks for. Only read, and only offered, in the browser
    /// (`prefers-contrast: more`); desktop does not read the OS (#782).
    System,
    Normal,
    High,
}

impl Default for Contrast {
    fn default() -> Self {
        Self::CHOICES[0]
    }
}

impl Contrast {
    /// The choices this target offers: no "System" where it would do nothing.
    #[cfg(target_arch = "wasm32")]
    pub const CHOICES: &'static [Contrast] = &[Contrast::System, Contrast::Normal, Contrast::High];
    #[cfg(not(target_arch = "wasm32"))]
    pub const CHOICES: &'static [Contrast] = &[Contrast::Normal, Contrast::High];

    pub fn label(self) -> &'static str {
        match self {
            Contrast::System => "System",
            Contrast::Normal => "Normal",
            Contrast::High => "High",
        }
    }

    /// A saved choice this target does not offer shows and acts as Normal.
    #[must_use]
    pub fn offered(self) -> Self {
        if Self::CHOICES.contains(&self) {
            self
        } else {
            Contrast::Normal
        }
    }

    /// Is high contrast on, given what the system asks for?
    #[must_use]
    pub fn high(self, system: bool) -> bool {
        match self {
            Contrast::System => system,
            Contrast::Normal => false,
            Contrast::High => true,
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
    /// Turn the window's own motion off (#642 stage 4).
    pub reduce_motion: ReduceMotion,
    /// Normal or high-contrast colours (#642 stage 4).
    pub contrast: Contrast,
    /// Infer coincident / horizontal / vertical constraints while drawing (§5).
    pub auto_constrain: bool,
    /// User machine profiles (SPEC §7, #236, #286); presets are compiled
    /// in. Read leniently: a bad stored profile is dropped on its own
    /// rather than resetting every setting.
    /// The ones in use are in `library`; these are frozen at the move to it
    /// (#571), like `brushes`.
    #[serde(deserialize_with = "lenient_profiles")]
    pub profiles: Vec<locus_export::MachineProfile>,
    /// The toolbar pins from before the library, read from their own key at
    /// start: what the move to the library takes them from.
    #[serde(skip)]
    pub stored_pins: Vec<locus_export::library::ToolbarGroup>,
    /// The user's brush library (#435) as it was when it moved to the
    /// library file (#571): frozen there, for an older Locus. Until the
    /// move has worked it is still the home. Read leniently.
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
    /// The user's gradient presets (#436), frozen at the move to the
    /// library file like `brushes`. Read leniently, like the profiles.
    #[serde(default, deserialize_with = "lenient_presets")]
    pub gradient_presets: Vec<GradientPreset>,
    /// How layer blending is drawn on the canvas (#565). A value this
    /// version doesn't know is the default.
    #[serde(default, deserialize_with = "lenient_renderer")]
    pub blend_renderer: BlendRenderer,
    /// Drawing preferences (Preferences ▸ Drawing, #662).
    pub drawing: Drawing,
    /// What SVG, PDF and PNG export writes gradients as (#649), asked in the
    /// export dialog and kept between runs.
    pub export_gradients: locus_export::GradientsAs,
    /// Whether an exported PDF is compressed (#1045), ticked in the export
    /// dialog and kept between runs.
    pub export_pdf_compress: bool,
    /// The Brush section's Edit switch (#625): a changed setting goes to
    /// every line with the brush, not only the selected one.
    pub brush_edit_all: bool,
    /// The kinds already moved to the library file on this computer
    /// (#571, ADR 0020 §6).
    pub library_moved: Vec<String>,
    /// The folder the user chose for the library (#571, ADR 0020 §4), on
    /// this computer; `None` for Locus's data folder. Desktop only.
    pub library_folder: Option<String>,
    /// Colour schemes while the library hasn't moved to its file (#623);
    /// afterwards they are in [`Self::library`] only.
    pub schemes: Vec<locus_export::library::LibScheme>,
    /// The colour scheme shown in the Colours pane and under every colour
    /// picker (#623), by uid. This computer's choice, not the library's.
    pub scheme: Option<u64>,
    /// The user library in use (#571): gradient presets and brushes. Kept
    /// in its own file by `library_store`, never in the settings.
    #[serde(skip)]
    pub library: locus_export::library::Library,
    /// Why GPU blending can't be used on this computer, if it can't (#565):
    /// found at start from the graphics device, never stored.
    #[serde(skip, default = "no_gpu")]
    pub gpu_unavailable: Option<&'static str>,
}

/// Until the app has looked at the graphics device.
pub const NO_GPU: &str = "Not available: Locus isn't drawing with a graphics device.";

#[allow(clippy::unnecessary_wraps)]
fn no_gpu() -> Option<&'static str> {
    Some(NO_GPU)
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
    /// By the graphics card, where it can.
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
            BlendRenderer::Gpu => {
                "Drawn by the graphics card, smooth while zooming. Uses at most 512 MB of graphics memory (256 MB on built-in graphics); a larger canvas is drawn by the Raster preview"
            }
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
        match self.unavailable(self.blend_renderer) {
            None => self.blend_renderer,
            Some(_) => BlendRenderer::Raster,
        }
    }

    /// Why `r` can't be used here, if it can't.
    #[must_use]
    pub fn unavailable(&self, r: BlendRenderer) -> Option<&'static str> {
        match r {
            BlendRenderer::Raster => None,
            BlendRenderer::Gpu => self.gpu_unavailable,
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
    /// Keep `gradient` as preset `name` in the library, over one of that
    /// name. `false` for a name that can't be used, or when there are too
    /// many.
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
        let list = &mut self.library.gradients;
        if let Some(q) = list.iter_mut().find(|q| q.name == p.name) {
            q.gradient = p.gradient;
            q.with_type = p.with_type;
            return true;
        }
        if list.len() >= MAX_GRADIENT_PRESETS {
            return false;
        }
        let uid = gradient_uid(&p, list);
        list.push(locus_export::library::LibGradient {
            uid,
            name: p.name,
            with_type: p.with_type,
            gradient: p.gradient,
        });
        true
    }

    /// Move preset `i` by `by` places in the list, which is the order the
    /// presets are shown in (#517); `false` if it would leave the list.
    pub fn move_gradient(&mut self, i: usize, by: isize) -> bool {
        let list = &mut self.library.gradients;
        let Some(to) = i.checked_add_signed(by).filter(|t| *t < list.len()) else {
            return false;
        };
        if i >= list.len() || to == i {
            return false;
        }
        let item = list.remove(i);
        list.insert(to, item);
        true
    }

    /// Rename preset `i`; `false` for a name that can't be used or is taken.
    pub fn rename_gradient(&mut self, i: usize, name: &str) -> bool {
        let name = name.trim();
        let list = &mut self.library.gradients;
        let taken = list
            .iter()
            .enumerate()
            .any(|(k, p)| k != i && p.name == name);
        let Some(p) = list.get_mut(i).filter(|_| !taken) else {
            return false;
        };
        let ok = GradientPreset {
            name: name.to_owned(),
            gradient: p.gradient.clone(),
            with_type: p.with_type,
        }
        .valid();
        if ok {
            name.clone_into(&mut p.name);
        }
        ok
    }
}

/// A uid for a gradient preset joining `taken`: from its content, so the
/// same preset made on two computers is one item when their libraries
/// merge (#571), and different ones don't collide as `max + 1` would.
#[must_use]
pub fn gradient_uid(p: &GradientPreset, taken: &[locus_export::library::LibGradient]) -> u64 {
    let uids: Vec<u64> = taken.iter().map(|g| g.uid).collect();
    content_uid(p, &uids)
}

/// A uid for a library item with this content, none of `taken`.
#[must_use]
pub fn content_uid<T: Serialize>(content: &T, taken: &[u64]) -> u64 {
    // FNV-1a: stable across builds and platforms, unlike `DefaultHasher`.
    let text = serde_json::to_string(content).unwrap_or_default();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    // Below u64::MAX / 2, as brush uids are, and never 0.
    let mut uid = 1 + h % (u64::MAX / 2 - 1);
    while taken.contains(&uid) {
        uid = uid % (u64::MAX / 2 - 1) + 1;
    }
    uid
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
    /// (on the curve, its midpoint, an intersection) and line up on a
    /// line's extension. Off, only points snap (#647).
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
    /// Outlines the user hid (#698) show as a faint guide. Off, they show
    /// only when hovered or selected, for a clean preview.
    pub hidden_outlines: bool,
    /// A hovered or selected hatched region says on the canvas when its
    /// hatch isn't written (#599, #697).
    pub hatch_notes: bool,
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
            hidden_outlines: true,
            hatch_notes: true,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            units: Units::default(),
            theme: Theme::default(),
            reduce_motion: ReduceMotion::default(),
            contrast: Contrast::default(),
            auto_constrain: true,
            profiles: Vec::new(),
            stored_pins: Vec::new(),
            brushes: Vec::new(),
            display: Display::default(),
            expand_tol: default_expand_tol(),
            gradient_presets: Vec::new(),
            blend_renderer: BlendRenderer::default(),
            drawing: Drawing::default(),
            export_gradients: locus_export::GradientsAs::default(),
            export_pdf_compress: true,
            brush_edit_all: false,
            library_moved: Vec::new(),
            library_folder: None,
            schemes: Vec::new(),
            scheme: None,
            library: locus_export::library::Library::default(),
            gpu_unavailable: no_gpu(),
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
            stored_pins: Vec::new(),
            units: Units::Inch,
            theme: Theme::Dark,
            reduce_motion: ReduceMotion::On,
            contrast: Contrast::High,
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
            export_gradients: locus_export::GradientsAs::Both,
            export_pdf_compress: false,
            brush_edit_all: true,
            library_moved: vec!["gradients".into()],
            library_folder: Some("/cloud/locus".into()),
            schemes: Vec::new(),
            scheme: Some(3),
            library: locus_export::library::Library::default(),
            gpu_unavailable: no_gpu(),
        };
        assert_eq!(Settings::from_json(&s.to_json().unwrap_or_default()), s);
    }

    /// #571: the library lives in its own file, never in the settings.
    #[test]
    fn the_library_is_not_stored_with_the_settings() {
        let mut s = Settings::default();
        assert!(s.keep_gradient(
            "Kept apart",
            &locus_doc::gradient::Gradient::linear_from([1, 2, 3]),
            false
        ));
        let json = s.to_json().unwrap_or_default();
        assert!(!json.contains("Kept apart"), "{json}");
        assert!(Settings::from_json(&json).library.gradients.is_empty());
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

    /// #436: presets are kept by name, over an old one of that name, and a
    /// bad stored one is dropped on its own.
    #[test]
    fn gradient_presets_are_kept_and_read_leniently() {
        let mut s = Settings::default();
        let g = locus_doc::gradient::Gradient::linear_from([1, 2, 3]);
        assert!(s.keep_gradient(" Mine ", &g, false));
        let mut other = g.clone();
        other.rotate_with_shape = false;
        assert!(s.keep_gradient("Mine", &other, false));
        assert_eq!(s.library.gradients.len(), 1);
        assert_eq!(s.library.gradients[0].gradient, other);
        assert!(!s.keep_gradient("", &g, false) && !s.keep_gradient(&"x".repeat(99), &g, true));
        // The settings' own (frozen, #571) list is still read leniently.
        s.gradient_presets = vec![GradientPreset {
            name: "Mine".into(),
            gradient: g,
            with_type: false,
        }];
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
        assert_eq!(s.blending(), BlendRenderer::Raster, "no graphics device");
        let here = Settings {
            gpu_unavailable: None,
            ..s.clone()
        };
        assert_eq!(here.blending(), BlendRenderer::Gpu);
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

    /// #697: View ▸ Hatch notes is on by default, on for settings saved
    /// before it existed, and kept when turned off.
    #[test]
    fn hatch_notes_default_on_and_persist() {
        assert!(Display::default().hatch_notes);
        let old: Display = serde_json::from_str(r#"{"grid":false}"#).unwrap_or_default();
        assert!(old.hatch_notes && !old.grid);
        let off = Display {
            hatch_notes: false,
            ..Display::default()
        };
        let back: Display = serde_json::from_str(&serde_json::to_string(&off).unwrap_or_default())
            .unwrap_or_default();
        assert!(!back.hatch_notes);
    }

    /// #517: a saved gradient preset moves earlier or later, and not off
    /// the ends.
    #[test]
    fn gradient_presets_reorder() {
        let mut s = Settings::default();
        let g = locus_doc::gradient::Gradient::linear_from([0, 0, 0]);
        for n in ["a", "b", "c"] {
            assert!(s.keep_gradient(n, &g, false));
        }
        let names = |s: &Settings| {
            s.library
                .gradients
                .iter()
                .map(|p| p.name.clone())
                .collect::<Vec<_>>()
        };
        assert!(s.move_gradient(0, 1));
        assert_eq!(names(&s), ["b", "a", "c"]);
        assert!(s.move_gradient(2, -1));
        assert_eq!(names(&s), ["b", "c", "a"]);
        assert!(!s.move_gradient(0, -1), "already first");
        assert!(!s.move_gradient(2, 1), "already last");
        assert!(!s.move_gradient(7, 1), "no such preset");
        assert_eq!(names(&s), ["b", "c", "a"]);
    }
}
