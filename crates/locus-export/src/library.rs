// SPDX-License-Identifier: AGPL-3.0-or-later

//! The portable user library (#571, ADR 0020): one `.locuslib` file with
//! everything the user makes outside a document — gradient, dash and
//! extra-stroke presets, brushes, colour schemes, machine profiles and
//! toolbar pins — so it can be backed up, moved to another computer or
//! shared.
//!
//! ```json
//! { "locuslib": 1, "kinds": { "brushes": [ … ], "gradients": [ … ], … } }
//! ```
//!
//! Every kind is a list of items, each with a key that survives a rename
//! (a brush's or gradient's `uid`, a machine profile's `id`, a toolbar
//! group's name). A new kind is a new list, not a new version: a kind this
//! build doesn't know is kept exactly as it was, so an older Locus sharing
//! the file never loses a newer one's work. `locuslib` goes up only when an
//! existing list changes meaning; a newer file is refused with the reason.
//!
//! The library type holds only these kinds, so nothing else in the app's
//! settings (the MCP token, plugin grants, recent files, window layout) can
//! end up in a file (ADR 0020 §2).
//!
//! A file is untrusted input: its size is checked before parsing and its
//! counts before use, and every item is checked on its own. A bad item is
//! skipped and counted; it never fails the rest. Nothing panics, and
//! nothing from a file is logged. No I/O here: the app reads and writes.

use std::collections::{BTreeMap, BTreeSet};

use locus_doc::gradient::Gradient;
use locus_stroke::{Brush, Dash, StrokeLayer};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::profile::MachineProfile;

/// The newest file version read and the one written.
pub const LIBRARY_VERSION: u32 = 1;
/// Largest library file read.
pub const MAX_LIBRARY_BYTES: usize = 32 * 1024 * 1024;
/// Most gradient presets.
pub const MAX_GRADIENTS: usize = 256;
/// Most dash presets, and most extra-stroke presets (#721).
pub const MAX_DASHES: usize = 256;
pub const MAX_STROKE_PRESETS: usize = 256;
/// Most machine profiles.
pub const MAX_MACHINES: usize = 64;
/// Most colour schemes, and colours in one (#623).
pub const MAX_SCHEMES: usize = 256;
pub const MAX_SCHEME_COLOURS: usize = 256;
/// Most toolbar groups, pins in one, and characters in a pin's id.
pub const MAX_TOOLBAR_GROUPS: usize = 64;
pub const MAX_PINS: usize = 64;
pub const MAX_PIN_ID: usize = 128;
/// Longest name of a gradient preset or toolbar group, in characters.
pub const MAX_NAME: usize = 80;
/// What a kept-both item of this computer's is called after (§5).
pub const THIS_COMPUTER: &str = " (this computer)";

/// A saved gradient (#436, #580).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibGradient {
    pub uid: u64,
    pub name: String,
    /// Picking it sets the gradient's type too, not only its colours.
    #[serde(default)]
    pub with_type: bool,
    pub gradient: Gradient,
}

/// One colour of a scheme (#623). The name may be empty: it is then shown
/// by its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibColour {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub rgb: [u8; 3],
}

/// A named set of colours to pick from (#623). Picking one copies it:
/// nothing in a document refers to a scheme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibScheme {
    pub uid: u64,
    pub name: String,
    #[serde(default)]
    pub colours: Vec<LibColour>,
}

/// A saved dash pattern (#721).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibDash {
    pub uid: u64,
    pub name: String,
    pub dash: Dash,
}

/// A saved set of extra strokes (#721), in millimetres as they were set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibStrokes {
    pub uid: u64,
    pub name: String,
    pub strokes: Vec<StrokeLayer>,
    /// Picking it sizes the strokes to the line's width, not in millimetres.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub scale: bool,
    /// The width of the line it was saved from, mm: what `scale` scales from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_width: Option<f64>,
}

/// One ribbon group's pinned actions (#299), in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolbarGroup {
    pub group: String,
    pub pins: Vec<String>,
}

/// Everything in a library. Kinds this build doesn't know are kept in
/// `other`, as they were read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Library {
    pub gradients: Vec<LibGradient>,
    pub dashes: Vec<LibDash>,
    pub strokes: Vec<LibStrokes>,
    pub brushes: Vec<Brush>,
    pub schemes: Vec<LibScheme>,
    pub machines: Vec<MachineProfile>,
    pub toolbar: Vec<ToolbarGroup>,
    pub other: BTreeMap<String, Value>,
}

/// Why a library file was refused as a whole. Never names the file or
/// anything in it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LibraryError {
    #[error("the library file is too large")]
    TooLarge,
    #[error("this is not a Locus library file")]
    NotALibrary,
    #[error("the library file was made by a newer version of Locus")]
    TooNew,
}

/// What was left out of a file that was read: per kind, how many items
/// weren't valid, repeated another's key or were past the limit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skipped(pub BTreeMap<&'static str, usize>);

impl Skipped {
    /// Nothing was left out.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// One sentence per kind: "2 brushes were not valid and were left out."
    #[must_use]
    pub fn sentences(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|(kind, n)| {
                let (one, many) = noun(kind);
                if *n == 1 {
                    format!("1 {one} was not valid and was left out.")
                } else {
                    format!("{n} {many} were not valid and were left out.")
                }
            })
            .collect()
    }
}

fn noun(kind: &str) -> (&'static str, &'static str) {
    match kind {
        Kind::GRADIENTS => ("gradient", "gradients"),
        Kind::DASHES => ("dash preset", "dash presets"),
        Kind::STROKES => ("stroke preset", "stroke presets"),
        Kind::BRUSHES => ("brush", "brushes"),
        Kind::SCHEMES => ("colour scheme", "colour schemes"),
        Kind::MACHINES => ("machine profile", "machine profiles"),
        _ => ("toolbar group", "toolbar groups"),
    }
}

/// The kinds' names in the file.
struct Kind;
impl Kind {
    const GRADIENTS: &'static str = "gradients";
    const DASHES: &'static str = "dashes";
    const STROKES: &'static str = "strokes";
    const BRUSHES: &'static str = "brushes";
    const SCHEMES: &'static str = "schemes";
    const MACHINES: &'static str = "machines";
    const TOOLBAR: &'static str = "toolbar";
}

/// A name a person typed: not blank, bounded, no control characters.
fn good_name(name: &str, most: usize) -> bool {
    !name.trim().is_empty() && name.chars().count() <= most && !name.chars().any(char::is_control)
}

/// `name` with [`THIS_COMPUTER`] after it, shortened to stay within `most`.
fn this_computer(name: &str, most: usize) -> String {
    let room = most.saturating_sub(THIS_COMPUTER.chars().count());
    let base: String = name.chars().take(room).collect();
    format!("{}{THIS_COMPUTER}", base.trim_end())
}

/// One kind of library item.
trait Item: Clone + PartialEq + Serialize + DeserializeOwned {
    const KIND: &'static str;
    const MAX: usize;
    /// What identifies it across renames and computers.
    fn key(&self) -> String;
    /// Is it valid (it came from an untrusted file)?
    fn check(&self) -> bool;
    /// A copy kept beside another's change to the same item (§5), with a
    /// key none of `taken` has; `None` when the kind keeps one only (a
    /// toolbar group: this computer's wins).
    fn kept_both(&self, taken: &BTreeSet<String>) -> Option<Self>;
    /// What a person calls it.
    fn name(&self) -> &str;
    /// Most characters in its name.
    const MAX_NAME: usize;
    fn set_name(&mut self, name: String);
    /// It, under `other`'s key: replacing an item keeps what refers to it
    /// (a machine profile's `id`, which documents name) pointing at it.
    fn with_key_of(&self, other: &Self) -> Self;
}

/// The smallest `u64` key above every number in `taken` and `floor`.
fn next_uid(taken: &BTreeSet<String>, floor: u64) -> u64 {
    taken
        .iter()
        .filter_map(|k| k.parse::<u64>().ok())
        .filter(|u| *u < u64::MAX / 2)
        .max()
        .map_or(floor, |m| m.saturating_add(1).max(floor))
}

impl Item for LibGradient {
    const KIND: &'static str = Kind::GRADIENTS;
    const MAX: usize = MAX_GRADIENTS;
    fn key(&self) -> String {
        self.uid.to_string()
    }
    fn check(&self) -> bool {
        self.uid != 0 && good_name(&self.name, MAX_NAME) && self.gradient.validate().is_ok()
    }
    fn kept_both(&self, taken: &BTreeSet<String>) -> Option<Self> {
        Some(Self {
            uid: next_uid(taken, 1),
            name: this_computer(&self.name, MAX_NAME),
            ..self.clone()
        })
    }
    fn name(&self) -> &str {
        &self.name
    }
    const MAX_NAME: usize = MAX_NAME;
    fn set_name(&mut self, name: String) {
        self.name = name;
    }
    fn with_key_of(&self, other: &Self) -> Self {
        Self {
            uid: other.uid,
            ..self.clone()
        }
    }
}

impl Item for LibDash {
    const KIND: &'static str = Kind::DASHES;
    const MAX: usize = MAX_DASHES;
    fn key(&self) -> String {
        self.uid.to_string()
    }
    // The pattern itself is checked as it is read (`Dash::new`).
    fn check(&self) -> bool {
        self.uid != 0 && good_name(&self.name, MAX_NAME)
    }
    fn kept_both(&self, taken: &BTreeSet<String>) -> Option<Self> {
        Some(Self {
            uid: next_uid(taken, 1),
            name: this_computer(&self.name, MAX_NAME),
            ..self.clone()
        })
    }
    fn name(&self) -> &str {
        &self.name
    }
    const MAX_NAME: usize = MAX_NAME;
    fn set_name(&mut self, name: String) {
        self.name = name;
    }
    fn with_key_of(&self, other: &Self) -> Self {
        Self {
            uid: other.uid,
            ..self.clone()
        }
    }
}

impl Item for LibStrokes {
    const KIND: &'static str = Kind::STROKES;
    const MAX: usize = MAX_STROKE_PRESETS;
    fn key(&self) -> String {
        self.uid.to_string()
    }
    fn check(&self) -> bool {
        self.uid != 0
            && good_name(&self.name, MAX_NAME)
            && (1..=locus_stroke::MAX_STROKE_LAYERS).contains(&self.strokes.len())
            && self.strokes.iter().all(|l| l.validate().is_ok())
            && self
                .line_width
                .is_none_or(|w| w > 0.0 && w <= locus_stroke::MAX_WIDTH)
    }
    fn kept_both(&self, taken: &BTreeSet<String>) -> Option<Self> {
        Some(Self {
            uid: next_uid(taken, 1),
            name: this_computer(&self.name, MAX_NAME),
            ..self.clone()
        })
    }
    fn name(&self) -> &str {
        &self.name
    }
    const MAX_NAME: usize = MAX_NAME;
    fn set_name(&mut self, name: String) {
        self.name = name;
    }
    fn with_key_of(&self, other: &Self) -> Self {
        Self {
            uid: other.uid,
            ..self.clone()
        }
    }
}

/// Bundled brushes' uids are below this (`brushes::starters`).
const FIRST_USER_BRUSH: u64 = 1000;

impl Item for Brush {
    const KIND: &'static str = Kind::BRUSHES;
    const MAX: usize = crate::brushes::MAX_LIBRARY_BRUSHES;
    fn key(&self) -> String {
        self.uid.to_string()
    }
    fn check(&self) -> bool {
        self.uid >= FIRST_USER_BRUSH
            && good_name(&self.name, locus_stroke::MAX_BRUSH_NAME)
            && self.validate().is_ok()
    }
    fn kept_both(&self, taken: &BTreeSet<String>) -> Option<Self> {
        Some(Self {
            uid: next_uid(taken, FIRST_USER_BRUSH),
            name: this_computer(&self.name, locus_stroke::MAX_BRUSH_NAME),
            ..self.clone()
        })
    }
    fn name(&self) -> &str {
        &self.name
    }
    const MAX_NAME: usize = locus_stroke::MAX_BRUSH_NAME;
    fn set_name(&mut self, name: String) {
        self.name = name;
    }
    fn with_key_of(&self, other: &Self) -> Self {
        Self {
            uid: other.uid,
            ..self.clone()
        }
    }
}

impl Item for LibScheme {
    const KIND: &'static str = Kind::SCHEMES;
    const MAX: usize = MAX_SCHEMES;
    fn key(&self) -> String {
        self.uid.to_string()
    }
    fn check(&self) -> bool {
        self.uid != 0
            && good_name(&self.name, MAX_NAME)
            && self.colours.len() <= MAX_SCHEME_COLOURS
            && self
                .colours
                .iter()
                .all(|c| c.name.is_empty() || good_name(&c.name, MAX_NAME))
    }
    fn kept_both(&self, taken: &BTreeSet<String>) -> Option<Self> {
        Some(Self {
            uid: next_uid(taken, 1),
            name: this_computer(&self.name, MAX_NAME),
            ..self.clone()
        })
    }
    fn name(&self) -> &str {
        &self.name
    }
    const MAX_NAME: usize = MAX_NAME;
    fn set_name(&mut self, name: String) {
        self.name = name;
    }
    fn with_key_of(&self, other: &Self) -> Self {
        Self {
            uid: other.uid,
            ..self.clone()
        }
    }
}

impl Item for MachineProfile {
    const KIND: &'static str = Kind::MACHINES;
    const MAX: usize = MAX_MACHINES;
    fn key(&self) -> String {
        self.id.clone()
    }
    fn check(&self) -> bool {
        // A preset can never be shadowed (§7).
        !crate::profile::is_builtin(&self.id) && self.validate().is_ok()
    }
    fn kept_both(&self, taken: &BTreeSet<String>) -> Option<Self> {
        // Another id: documents on the other computer keep pointing at
        // theirs. The slug stays within the id rules.
        let room = locus_doc::document::MAX_PROFILE_ID - "-here-99999".len();
        let base: String = self.id.chars().take(room).collect();
        let id = (1..100_000)
            .map(|n| {
                if n == 1 {
                    format!("{base}-here")
                } else {
                    format!("{base}-here-{n}")
                }
            })
            .find(|id| !taken.contains(id))?;
        Some(Self {
            id,
            name: this_computer(&self.name, crate::profile::MAX_NAME_CHARS),
            ..self.clone()
        })
    }
    fn name(&self) -> &str {
        &self.name
    }
    const MAX_NAME: usize = crate::profile::MAX_NAME_CHARS;
    fn set_name(&mut self, name: String) {
        self.name = name;
    }
    fn with_key_of(&self, other: &Self) -> Self {
        Self {
            id: other.id.clone(),
            ..self.clone()
        }
    }
}

impl Item for ToolbarGroup {
    const KIND: &'static str = Kind::TOOLBAR;
    const MAX: usize = MAX_TOOLBAR_GROUPS;
    fn key(&self) -> String {
        self.group.clone()
    }
    fn check(&self) -> bool {
        let id = |s: &str| {
            !s.is_empty() && s.len() <= MAX_PIN_ID && s.bytes().all(|b| b.is_ascii_graphic())
        };
        id(&self.group)
            && self.pins.len() <= MAX_PINS
            && self.pins.iter().all(|p| id(p))
            && self.pins.iter().collect::<BTreeSet<_>>().len() == self.pins.len()
    }
    fn kept_both(&self, _: &BTreeSet<String>) -> Option<Self> {
        None
    }
    fn name(&self) -> &str {
        &self.group
    }
    const MAX_NAME: usize = MAX_PIN_ID;
    // A group's name is its key: it is never renamed.
    fn set_name(&mut self, _: String) {}
    fn with_key_of(&self, other: &Self) -> Self {
        Self {
            group: other.group.clone(),
            ..self.clone()
        }
    }
}

/// The items of one kind that are valid, in order: the first of a key wins
/// and at most `T::MAX` are kept. The rest are counted in `skipped`.
fn read_kind<T: Item>(value: Option<Value>, skipped: &mut Skipped) -> Vec<T> {
    let Some(value) = value else {
        return Vec::new();
    };
    let Value::Array(raw) = value else {
        // Not a list at all: one bad entry.
        *skipped.0.entry(T::KIND).or_default() += 1;
        return Vec::new();
    };
    let mut out: Vec<T> = Vec::new();
    let mut keys = BTreeSet::new();
    let mut bad = 0;
    for v in raw {
        match serde_json::from_value::<T>(v) {
            Ok(item) if out.len() < T::MAX && item.check() && keys.insert(item.key()) => {
                out.push(item);
            }
            _ => bad += 1,
        }
    }
    if bad > 0 {
        *skipped.0.entry(T::KIND).or_default() += bad;
    }
    out
}

/// The version alone, so a newer file is told apart from a broken one.
#[derive(Deserialize)]
struct Header {
    locuslib: u32,
}

#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    kinds: serde_json::Map<String, Value>,
}

/// Reads a library file: the library, and what was left out of it.
///
/// # Errors
/// [`LibraryError`] when the file as a whole is too large, isn't a library
/// or is newer than this build. Bad items are skipped, not errors.
pub fn parse(text: &str) -> Result<(Library, Skipped), LibraryError> {
    if text.len() > MAX_LIBRARY_BYTES {
        return Err(LibraryError::TooLarge);
    }
    let h: Header = serde_json::from_str(text).map_err(|_| LibraryError::NotALibrary)?;
    match h.locuslib {
        0 => return Err(LibraryError::NotALibrary),
        v if v > LIBRARY_VERSION => return Err(LibraryError::TooNew),
        _ => {}
    }
    let mut kinds = serde_json::from_str::<Body>(text)
        .map_err(|_| LibraryError::NotALibrary)?
        .kinds;
    let mut skipped = Skipped::default();
    let lib = Library {
        gradients: read_kind(kinds.remove(Kind::GRADIENTS), &mut skipped),
        dashes: read_kind(kinds.remove(Kind::DASHES), &mut skipped),
        strokes: read_kind(kinds.remove(Kind::STROKES), &mut skipped),
        brushes: read_kind(kinds.remove(Kind::BRUSHES), &mut skipped),
        schemes: read_kind(kinds.remove(Kind::SCHEMES), &mut skipped),
        machines: read_kind(kinds.remove(Kind::MACHINES), &mut skipped),
        toolbar: read_kind(kinds.remove(Kind::TOOLBAR), &mut skipped),
        other: kinds.into_iter().collect(),
    };
    Ok((lib, skipped))
}

/// Writes a library file. Stable (SPEC §10): the same library gives the
/// same bytes. Empty kinds are left out, so a one-kind export is the same
/// format with one list.
#[must_use]
pub fn write(lib: &Library) -> String {
    let mut kinds: BTreeMap<String, Value> = lib.other.clone();
    let mut put = |kind: &str, v: Result<Value, serde_json::Error>, empty: bool| {
        if let (false, Ok(v)) = (empty, v) {
            kinds.insert(kind.to_owned(), v);
        }
    };
    put(
        Kind::GRADIENTS,
        serde_json::to_value(&lib.gradients),
        lib.gradients.is_empty(),
    );
    put(
        Kind::DASHES,
        serde_json::to_value(&lib.dashes),
        lib.dashes.is_empty(),
    );
    put(
        Kind::STROKES,
        serde_json::to_value(&lib.strokes),
        lib.strokes.is_empty(),
    );
    put(
        Kind::BRUSHES,
        serde_json::to_value(&lib.brushes),
        lib.brushes.is_empty(),
    );
    put(
        Kind::SCHEMES,
        serde_json::to_value(&lib.schemes),
        lib.schemes.is_empty(),
    );
    put(
        Kind::MACHINES,
        serde_json::to_value(&lib.machines),
        lib.machines.is_empty(),
    );
    put(
        Kind::TOOLBAR,
        serde_json::to_value(&lib.toolbar),
        lib.toolbar.is_empty(),
    );
    let file = serde_json::json!({ "locuslib": LIBRARY_VERSION, "kinds": kinds });
    // A `Value` of plain data always serialises.
    serde_json::to_string_pretty(&file).unwrap_or_default()
}

/// A kind of library item, as the user picks it in Export and Import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LibKind {
    Gradients,
    Dashes,
    Strokes,
    Brushes,
    Schemes,
    Machines,
    Toolbar,
}

impl LibKind {
    pub const ALL: [Self; 7] = [
        Self::Gradients,
        Self::Dashes,
        Self::Strokes,
        Self::Brushes,
        Self::Schemes,
        Self::Machines,
        Self::Toolbar,
    ];

    /// Its heading: "Gradients".
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Gradients => "Gradients",
            Self::Dashes => "Dash presets",
            Self::Strokes => "Stroke presets",
            Self::Brushes => "Brushes",
            Self::Schemes => "Colour schemes",
            Self::Machines => "Machine profiles",
            Self::Toolbar => "Toolbar pins",
        }
    }

    /// "1 gradient", "3 brushes".
    #[must_use]
    pub fn count(self, n: usize) -> String {
        let (one, many) = noun(self.key());
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Gradients => Kind::GRADIENTS,
            Self::Dashes => Kind::DASHES,
            Self::Strokes => Kind::STROKES,
            Self::Brushes => Kind::BRUSHES,
            Self::Schemes => Kind::SCHEMES,
            Self::Machines => Kind::MACHINES,
            Self::Toolbar => Kind::TOOLBAR,
        }
    }

    /// How many of this kind `lib` holds.
    #[must_use]
    pub fn len(self, lib: &Library) -> usize {
        match self {
            Self::Gradients => lib.gradients.len(),
            Self::Dashes => lib.dashes.len(),
            Self::Strokes => lib.strokes.len(),
            Self::Brushes => lib.brushes.len(),
            Self::Schemes => lib.schemes.len(),
            Self::Machines => lib.machines.len(),
            Self::Toolbar => lib.toolbar.len(),
        }
    }
}

impl Skipped {
    /// How many items were left out in all.
    #[must_use]
    pub fn total(&self) -> usize {
        self.0.values().sum()
    }
}

/// Only the `kinds` of `lib`, for an export of some of it. Kinds this build
/// doesn't know are never exported: they aren't the user's choice.
#[must_use]
pub fn subset(lib: &Library, kinds: &[LibKind]) -> Library {
    let has = |k| kinds.contains(&k);
    Library {
        gradients: if has(LibKind::Gradients) {
            lib.gradients.clone()
        } else {
            Vec::new()
        },
        dashes: if has(LibKind::Dashes) {
            lib.dashes.clone()
        } else {
            Vec::new()
        },
        strokes: if has(LibKind::Strokes) {
            lib.strokes.clone()
        } else {
            Vec::new()
        },
        brushes: if has(LibKind::Brushes) {
            lib.brushes.clone()
        } else {
            Vec::new()
        },
        schemes: if has(LibKind::Schemes) {
            lib.schemes.clone()
        } else {
            Vec::new()
        },
        machines: if has(LibKind::Machines) {
            lib.machines.clone()
        } else {
            Vec::new()
        },
        toolbar: if has(LibKind::Toolbar) {
            lib.toolbar.clone()
        } else {
            Vec::new()
        },
        other: BTreeMap::new(),
    }
}

/// A `.locusbrush` file (#435) read as a library of its brushes, checked as
/// a library's are.
///
/// # Errors
/// The brush file's own error, in words, when it isn't one.
pub fn from_brush_file(text: &str) -> Result<(Library, Skipped), String> {
    let brushes = crate::brushes::parse(text).map_err(|e| e.to_string())?;
    let mut skipped = Skipped::default();
    let value = serde_json::to_value(&brushes).ok();
    let brushes = read_kind(value, &mut skipped);
    Ok((
        Library {
            brushes,
            ..Library::default()
        },
        skipped,
    ))
}

/// What becomes of one item of an imported file (ADR 0020 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    /// Not in the library: added if ticked.
    New,
    /// The library has an item with its key (and other content), or with
    /// its name: `ours` is that item's place in its kind's list.
    Clash { ours: usize, by_name: bool },
}

/// One item of an imported file that isn't in the library already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    pub kind: LibKind,
    /// Its place in the file's list of its kind.
    pub index: usize,
    pub name: String,
    pub fate: Fate,
    /// The kind can keep two (a toolbar group can't: one per group).
    pub can_keep_both: bool,
}

/// What an import would do, before the user chooses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportPlan {
    /// In the file's order, kind by kind.
    pub items: Vec<Incoming>,
    /// Items the library has already, exactly: not listed.
    pub already: usize,
}

/// The user's answer for one [`Incoming`] item. For a new item, anything
/// but `Skip` adds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Choice {
    /// Add it beside the library's own, under a new key and, if the name is
    /// taken, a new name. The default: nothing is replaced unasked.
    #[default]
    KeepBoth,
    /// Put it in place of the library's item, keeping that item's key.
    Replace,
    Skip,
}

/// The library after an import, and what happened.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Imported {
    pub library: Library,
    pub added: usize,
    pub replaced: usize,
    /// Left out because the kind was full.
    pub full: usize,
}

/// What importing `theirs` into `ours` would do, for `kinds` only. Nothing
/// changes until [`apply_import`].
#[must_use]
pub fn plan_import(ours: &Library, theirs: &Library, kinds: &[LibKind]) -> ImportPlan {
    let mut plan = ImportPlan::default();
    for kind in kinds {
        match kind {
            LibKind::Gradients => plan_kind(*kind, &ours.gradients, &theirs.gradients, &mut plan),
            LibKind::Dashes => plan_kind(*kind, &ours.dashes, &theirs.dashes, &mut plan),
            LibKind::Strokes => plan_kind(*kind, &ours.strokes, &theirs.strokes, &mut plan),
            LibKind::Brushes => plan_kind(*kind, &ours.brushes, &theirs.brushes, &mut plan),
            LibKind::Schemes => plan_kind(*kind, &ours.schemes, &theirs.schemes, &mut plan),
            LibKind::Machines => plan_kind(*kind, &ours.machines, &theirs.machines, &mut plan),
            LibKind::Toolbar => plan_kind(*kind, &ours.toolbar, &theirs.toolbar, &mut plan),
        }
    }
    plan
}

/// Names compared as a person would: case and outer spaces don't count.
fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn plan_kind<T: Item>(kind: LibKind, ours: &[T], theirs: &[T], plan: &mut ImportPlan) {
    let can_keep_both = !matches!(kind, LibKind::Toolbar);
    for (index, t) in theirs.iter().enumerate() {
        let fate = if let Some(j) = ours.iter().position(|o| o.key() == t.key()) {
            if ours[j] == *t {
                plan.already += 1;
                continue;
            }
            Fate::Clash {
                ours: j,
                by_name: false,
            }
        } else if let Some(j) = ours.iter().position(|o| same_name(o.name(), t.name())) {
            Fate::Clash {
                ours: j,
                by_name: true,
            }
        } else {
            Fate::New
        };
        plan.items.push(Incoming {
            kind,
            index,
            name: t.name().to_owned(),
            fate,
            can_keep_both,
        });
    }
}

/// Imports `theirs` into `ours` as `plan` says, with `choices[i]` for
/// `plan.items[i]` (a missing choice is the default, Keep both). Nothing
/// is replaced unless its choice is `Replace`.
#[must_use]
pub fn apply_import(
    ours: &Library,
    theirs: &Library,
    plan: &ImportPlan,
    choices: &[Choice],
) -> Imported {
    let mut out = Imported::default();
    let picks = |kind: LibKind| {
        plan.items
            .iter()
            .enumerate()
            .filter(move |(_, inc)| inc.kind == kind)
            .map(|(i, inc)| (inc, choices.get(i).copied().unwrap_or_default()))
            .collect::<Vec<_>>()
    };
    out.library = Library {
        gradients: apply_kind(
            &ours.gradients,
            &theirs.gradients,
            &picks(LibKind::Gradients),
            &mut out,
        ),
        dashes: apply_kind(
            &ours.dashes,
            &theirs.dashes,
            &picks(LibKind::Dashes),
            &mut out,
        ),
        strokes: apply_kind(
            &ours.strokes,
            &theirs.strokes,
            &picks(LibKind::Strokes),
            &mut out,
        ),
        brushes: apply_kind(
            &ours.brushes,
            &theirs.brushes,
            &picks(LibKind::Brushes),
            &mut out,
        ),
        schemes: apply_kind(
            &ours.schemes,
            &theirs.schemes,
            &picks(LibKind::Schemes),
            &mut out,
        ),
        machines: apply_kind(
            &ours.machines,
            &theirs.machines,
            &picks(LibKind::Machines),
            &mut out,
        ),
        toolbar: apply_kind(
            &ours.toolbar,
            &theirs.toolbar,
            &picks(LibKind::Toolbar),
            &mut out,
        ),
        other: ours.other.clone(),
    };
    out
}

/// `name`, or "name (2)", "name (3)"… the first that none of `taken` is,
/// within `most` characters.
fn free_name(name: &str, taken: &[String], most: usize) -> String {
    let free = |n: &str| !taken.iter().any(|t| same_name(t, n));
    if free(name) {
        return name.to_owned();
    }
    (2..10_000)
        .map(|n| {
            let tail = format!(" ({n})");
            let room = most.saturating_sub(tail.chars().count());
            let base: String = name.chars().take(room).collect();
            format!("{}{tail}", base.trim_end())
        })
        .find(|n| free(n))
        .unwrap_or_else(|| name.to_owned())
}

fn apply_kind<T: Item>(
    ours: &[T],
    theirs: &[T],
    picks: &[(&Incoming, Choice)],
    out: &mut Imported,
) -> Vec<T> {
    let mut list = ours.to_vec();
    let mut keys: BTreeSet<String> = ours.iter().chain(theirs).map(Item::key).collect();
    let mut names: Vec<String> = ours.iter().map(|o| o.name().to_owned()).collect();
    for (inc, choice) in picks {
        let Some(item) = theirs.get(inc.index) else {
            continue;
        };
        let add = match (inc.fate, choice) {
            (_, Choice::Skip) => None,
            (Fate::Clash { ours: j, .. }, Choice::Replace) => {
                // Replacing only ever touches the library's own items, in
                // place: indexes into `ours` stay right.
                if let (Some(slot), Some(o)) = (list.get_mut(j), ours.get(j)) {
                    *slot = item.with_key_of(o);
                    out.replaced += 1;
                }
                None
            }
            (Fate::New, _) => Some(item.clone()),
            (Fate::Clash { .. }, Choice::KeepBoth) => item.kept_both(&keys).map(|mut copy| {
                copy.set_name(free_name(item.name(), &names, T::MAX_NAME));
                copy
            }),
        };
        if let Some(new) = add {
            if list.len() >= T::MAX {
                out.full += 1;
                continue;
            }
            keys.insert(new.key());
            names.push(new.name().to_owned());
            list.push(new);
            out.added += 1;
        }
    }
    list
}

/// Merges two computers' changes to a shared library (ADR 0020 §5): `base`
/// is what this computer last read, `ours` what it has now and `theirs`
/// what the file holds now. Item by item, by key:
///
/// | ours | theirs | result |
/// |---|---|---|
/// | unchanged | changed, added or deleted | theirs |
/// | changed, added or deleted | unchanged | ours |
/// | changed | changed (differently) | both, ours renamed "… (this computer)" |
/// | deleted | changed | theirs |
/// | changed | deleted | ours |
///
/// A toolbar group changed on both keeps this computer's. A kind this
/// build doesn't know is merged as a whole the same way. The order is
/// theirs, then what only ours has, in ours' order. No clock is compared.
#[must_use]
pub fn merge(base: &Library, ours: &Library, theirs: &Library) -> Library {
    Library {
        gradients: merge_kind(&base.gradients, &ours.gradients, &theirs.gradients),
        dashes: merge_kind(&base.dashes, &ours.dashes, &theirs.dashes),
        strokes: merge_kind(&base.strokes, &ours.strokes, &theirs.strokes),
        brushes: merge_kind(&base.brushes, &ours.brushes, &theirs.brushes),
        schemes: merge_kind(&base.schemes, &ours.schemes, &theirs.schemes),
        machines: merge_kind(&base.machines, &ours.machines, &theirs.machines),
        toolbar: merge_kind(&base.toolbar, &ours.toolbar, &theirs.toolbar),
        other: merge_other(&base.other, &ours.other, &theirs.other),
    }
}

fn merge_kind<T: Item>(base: &[T], ours: &[T], theirs: &[T]) -> Vec<T> {
    // One side didn't touch the kind: the other's, as it is, in its order.
    if ours == base {
        return theirs.to_vec();
    }
    if theirs == base || theirs == ours {
        return ours.to_vec();
    }
    let find = |list: &[T], k: &str| list.iter().find(|x| x.key() == k).cloned();
    let mut out: Vec<T> = Vec::new();
    let mut late: Vec<T> = Vec::new();
    let mut seen = BTreeSet::new();
    let order = theirs.iter().chain(ours).chain(base);
    for k in order.map(Item::key) {
        if !seen.insert(k.clone()) {
            continue;
        }
        let (b, o, t) = (find(base, &k), find(ours, &k), find(theirs, &k));
        let pick = if o == b {
            t
        } else if t == b || t == o {
            o
        } else {
            match (o, t) {
                (None, t) => t,
                (o, None) => o,
                (Some(o), Some(t)) => {
                    // Both changed it: theirs keeps the key, ours is kept
                    // beside it, unless the kind keeps one only.
                    let mut taken: BTreeSet<String> = base
                        .iter()
                        .chain(ours)
                        .chain(theirs)
                        .chain(&late)
                        .map(Item::key)
                        .collect();
                    match o.kept_both(&taken) {
                        Some(mine) => {
                            taken.insert(mine.key());
                            late.push(mine);
                            Some(t)
                        }
                        None => Some(o),
                    }
                }
            }
        };
        out.extend(pick);
    }
    out.extend(late);
    out.truncate(T::MAX);
    out
}

fn merge_other(
    base: &BTreeMap<String, Value>,
    ours: &BTreeMap<String, Value>,
    theirs: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let keys: BTreeSet<&String> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    keys.into_iter()
        .filter_map(|k| {
            let (b, o, t) = (base.get(k), ours.get(k), theirs.get(k));
            let pick = if o == b { t } else { o };
            pick.map(|v| (k.clone(), v.clone()))
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn gradient(uid: u64, name: &str, blue: u8) -> LibGradient {
        LibGradient {
            uid,
            name: name.to_owned(),
            with_type: false,
            gradient: Gradient::linear_from([0, 0, blue]),
        }
    }

    fn brush(uid: u64, name: &str) -> Brush {
        Brush {
            uid,
            name: name.to_owned(),
            ..crate::brushes::starters()[0].clone()
        }
    }

    fn machine(id: &str, name: &str) -> MachineProfile {
        MachineProfile {
            id: id.to_owned(),
            name: name.to_owned(),
            ..crate::profile::presets()[0].clone()
        }
    }

    fn scheme(uid: u64, name: &str) -> LibScheme {
        LibScheme {
            uid,
            name: name.to_owned(),
            colours: vec![
                LibColour {
                    name: "Rust".into(),
                    rgb: [183, 65, 14],
                },
                LibColour {
                    name: String::new(),
                    rgb: [255, 191, 0],
                },
            ],
        }
    }

    #[test]
    fn hostile_schemes_are_left_out() {
        let colour = |name: &str| LibColour {
            name: name.to_owned(),
            rgb: [1, 2, 3],
        };
        let mut too_many = scheme(3, "Too many");
        too_many.colours = vec![colour(""); MAX_SCHEME_COLOURS + 1];
        let mut bell = scheme(4, "Bell");
        bell.colours.push(colour("a\u{7}b"));
        let mut long = scheme(5, "Long");
        long.colours.push(colour(&"n".repeat(MAX_NAME + 1)));
        let mut v: Value = serde_json::from_str(&write(&sample())).unwrap();
        v["kinds"]["schemes"].as_array_mut().unwrap().extend([
            serde_json::to_value(scheme(0, "No uid")).unwrap(),
            serde_json::to_value(scheme(2, "   ")).unwrap(),
            serde_json::to_value(too_many).unwrap(),
            serde_json::to_value(bell).unwrap(),
            serde_json::to_value(long).unwrap(),
            serde_json::to_value(scheme(1, "Same uid again")).unwrap(),
            serde_json::json!({ "uid": 6, "name": "x", "colours": [{ "rgb": [1, 2, 999] }] }),
            serde_json::json!({ "uid": 7, "name": "x", "colours": [{ "rgb": [1, 2] }] }),
        ]);
        let (lib, skipped) = parse(&v.to_string()).unwrap();
        assert_eq!(lib.schemes, sample().schemes);
        assert_eq!(skipped.0, BTreeMap::from([("schemes", 8)]));
        assert_eq!(
            skipped.sentences(),
            ["8 colour schemes were not valid and were left out."]
        );
    }

    fn dash(uid: u64, name: &str, on: f64) -> LibDash {
        LibDash {
            uid,
            name: name.to_owned(),
            dash: Dash::new(&[on, 2.0], 0.0, locus_stroke::DashAlign::Exact).unwrap(),
        }
    }

    fn strokes(uid: u64, name: &str, offset: f64) -> LibStrokes {
        LibStrokes {
            uid,
            name: name.to_owned(),
            strokes: vec![StrokeLayer {
                offset,
                ..StrokeLayer::default()
            }],
            scale: false,
            line_width: None,
        }
    }

    /// #721: whether a stroke preset scales is kept with it; one that
    /// doesn't is written as it was before the switch existed.
    #[test]
    fn a_stroke_preset_keeps_its_scale_switch() {
        let mut lib = presets(&[], &[(1, "Rails")]);
        assert!(!write(&lib).contains("scale"));
        lib.strokes[0].scale = true;
        lib.strokes[0].line_width = Some(0.5);
        let (back, skipped) = parse(&write(&lib)).unwrap();
        assert!(skipped.is_empty());
        assert_eq!(back, lib);
        lib.strokes[0].line_width = Some(-1.0);
        let (back, _) = parse(&write(&lib)).unwrap();
        assert!(back.strokes.is_empty());
    }

    fn presets(dashes: &[(u64, &str)], lines: &[(u64, &str)]) -> Library {
        Library {
            dashes: dashes.iter().map(|(u, n)| dash(*u, n, 3.0)).collect(),
            strokes: lines.iter().map(|(u, n)| strokes(*u, n, 1.0)).collect(),
            ..Library::default()
        }
    }

    /// #721: dash and extra-stroke presets are kinds of their own.
    #[test]
    fn style_presets_round_trip_and_export_on_their_own() {
        let lib = presets(&[(1, "Stitch"), (2, "Fold")], &[(1, "Rails")]);
        let text = write(&lib);
        let (back, skipped) = parse(&text).unwrap();
        assert!(skipped.is_empty());
        assert_eq!(back, lib);
        assert_eq!(write(&back), text);
        let only = subset(&lib, &[LibKind::Strokes]);
        assert!(only.dashes.is_empty());
        assert_eq!(only.strokes, lib.strokes);
        assert!(!write(&only).contains("dashes"));
    }

    #[test]
    fn bad_style_presets_are_skipped_and_counted() {
        let line = serde_json::json!({"offset": 1.0, "width": 0.4});
        let dash = serde_json::json!({"pattern": [3.0, 2.0]});
        let file = serde_json::json!({"locuslib": 1, "kinds": {
            "dashes": [
                {"uid": 1, "name": "Good", "dash": dash},
                {"uid": 2, "name": "All zero", "dash": {"pattern": [0.0, 0.0]}},
                {"uid": 0, "name": "No uid", "dash": dash},
                {"uid": 3, "name": " ", "dash": dash},
                {"uid": 1, "name": "Same uid", "dash": dash},
            ],
            "strokes": [
                {"uid": 1, "name": "Good", "strokes": [line]},
                {"uid": 2, "name": "None", "strokes": []},
                {"uid": 3, "name": "Too many", "strokes": vec![line.clone(); 16]},
                {"uid": 4, "name": "No width", "strokes": [{"offset": 1.0, "width": -1.0}]},
            ],
        }});
        let (lib, skipped) = parse(&file.to_string()).unwrap();
        assert_eq!(lib.dashes.len(), 1);
        assert_eq!(lib.strokes.len(), 1);
        assert_eq!(
            skipped.sentences(),
            [
                "4 dash presets were not valid and were left out.",
                "3 stroke presets were not valid and were left out.",
            ]
        );
    }

    #[test]
    fn style_preset_counts_past_the_limit_are_left_out() {
        let lib = Library {
            dashes: (1..=MAX_DASHES as u64 + 1)
                .map(|u| dash(u, "d", 3.0))
                .collect(),
            strokes: (1..=MAX_STROKE_PRESETS as u64 + 1)
                .map(|u| strokes(u, "s", 1.0))
                .collect(),
            ..Library::default()
        };
        let (back, skipped) = parse(&write(&lib)).unwrap();
        assert_eq!(back.dashes.len(), MAX_DASHES);
        assert_eq!(back.strokes.len(), MAX_STROKE_PRESETS);
        assert_eq!(skipped.total(), 2);
    }

    #[test]
    fn style_presets_import_keep_both_replace_or_skip() {
        let ours = presets(&[(1, "Stitch")], &[(1, "Rails")]);
        let theirs = Library {
            dashes: vec![dash(1, "Stitch", 9.0)],
            strokes: vec![strokes(1, "Rails", 9.0)],
            ..Library::default()
        };
        let (plan, both) = import(&ours, &theirs, &[]);
        assert_eq!(plan.items.len(), 2);
        assert_eq!(both.library.dashes.len(), 2);
        assert_eq!(both.library.dashes[1].name, "Stitch (2)");
        assert_ne!(both.library.dashes[1].uid, 1);
        assert_eq!(both.library.strokes[1].name, "Rails (2)");
        let (_, replaced) = import(&ours, &theirs, &[Choice::Replace, Choice::Skip]);
        assert_eq!(replaced.library.dashes, theirs.dashes);
        assert_eq!(replaced.library.strokes, ours.strokes);
    }

    #[test]
    fn a_renamed_style_preset_is_the_same_item() {
        let base = presets(&[(1, "Stitch")], &[(1, "Rails")]);
        let theirs = presets(&[(1, "Sewing")], &[(1, "Track")]);
        assert_eq!(merge(&base, &base, &theirs), theirs);
        assert_eq!(merge(&base, &theirs, &base), theirs);
    }

    /// #721, ADR 0020 §5: a reorder made on one computer is kept whole.
    #[test]
    fn a_reorder_on_one_side_is_kept() {
        let base = presets(&[(1, "A"), (2, "B"), (3, "C")], &[(1, "A"), (2, "B")]);
        let moved = presets(&[(3, "C"), (1, "A"), (2, "B")], &[(2, "B"), (1, "A")]);
        assert_eq!(merge(&base, &moved, &base), moved);
        assert_eq!(merge(&base, &base, &moved), moved);
    }

    /// #721, ADR 0020 §5: when both computers changed the list, the file's
    /// order wins, then what only this computer has. Nothing is lost.
    #[test]
    fn a_reorder_on_both_sides_takes_the_files_order() {
        let base = presets(&[(1, "A"), (2, "B"), (3, "C")], &[]);
        let ours = presets(&[(3, "C"), (4, "Mine"), (1, "A"), (2, "B")], &[]);
        let theirs = presets(&[(2, "B"), (1, "A"), (3, "C")], &[]);
        let out = merge(&base, &ours, &theirs);
        let names: Vec<&str> = out.dashes.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["B", "A", "C", "Mine"]);
    }

    #[test]
    fn schemes_past_the_limit_are_left_out() {
        let lib = Library {
            schemes: (1..=MAX_SCHEMES as u64 + 2)
                .map(|u| scheme(u, "s"))
                .collect(),
            ..Library::default()
        };
        let (back, skipped) = parse(&write(&lib)).unwrap();
        assert_eq!(back.schemes.len(), MAX_SCHEMES);
        assert_eq!(skipped.0["schemes"], 2);
    }

    #[test]
    fn schemes_export_import_and_merge_like_the_other_kinds() {
        let ours = sample();
        let sub = subset(&ours, &[LibKind::Schemes]);
        assert_eq!(sub.schemes, ours.schemes);
        assert!(sub.gradients.is_empty() && sub.brushes.is_empty());
        // Imported into an empty library, it is the same scheme.
        let (_, done) = import(&Library::default(), &sub, &[]);
        assert_eq!(done.library.schemes, ours.schemes);
        // A changed copy comes in beside ours.
        let mut theirs = sub.clone();
        theirs.schemes[0].colours.pop();
        let (_, done) = import(&ours, &theirs, &[]);
        assert_eq!(done.library.schemes.len(), 2);
        assert_eq!(done.library.schemes[0], ours.schemes[0]);
        assert_eq!(done.library.schemes[1].name, "Autumn (2)");
        // Changed on both computers: both are kept (ADR 0020 §5).
        let mut here = ours.clone();
        here.schemes[0].colours[0].rgb = [9, 9, 9];
        let mut there = ours.clone();
        there.schemes[0].colours.pop();
        let m = merge(&ours, &here, &there);
        assert_eq!(m.schemes[0], there.schemes[0]);
        assert_eq!(m.schemes[1].name, "Autumn (this computer)");
        assert_eq!(m.schemes[1].colours, here.schemes[0].colours);
    }

    fn sample() -> Library {
        Library {
            gradients: vec![gradient(1, "Sunset", 0), gradient(2, "Sea", 200)],
            brushes: vec![brush(1000, "Mine")],
            schemes: vec![scheme(1, "Autumn")],
            machines: vec![machine("my-laser", "My laser")],
            toolbar: vec![ToolbarGroup {
                group: "create".into(),
                pins: vec!["sketch.line".into(), "sketch.circle".into()],
            }],
            ..Library::default()
        }
    }

    #[test]
    fn a_library_round_trips_and_writes_the_same_bytes() {
        let lib = sample();
        let text = write(&lib);
        assert!(text.contains("\"locuslib\": 1"));
        let (back, skipped) = parse(&text).unwrap();
        assert!(skipped.is_empty());
        assert_eq!(back, lib);
        assert_eq!(write(&back), text);
    }

    #[test]
    fn one_kind_exports_as_a_library_with_one_list() {
        let lib = Library {
            brushes: sample().brushes,
            ..Library::default()
        };
        let text = write(&lib);
        assert!(!text.contains("gradients") && !text.contains("machines"));
        assert_eq!(parse(&text).unwrap().0, lib);
    }

    #[test]
    fn a_kind_this_build_doesnt_know_is_kept_as_it_was() {
        let mut v: Value = serde_json::from_str(&write(&sample())).unwrap();
        v["kinds"]["swatches"] = serde_json::json!([{ "uid": 7, "rgb": [1, 2, 3] }]);
        let (lib, skipped) = parse(&v.to_string()).unwrap();
        assert!(skipped.is_empty());
        assert_eq!(
            lib.other["swatches"],
            serde_json::json!([{ "uid": 7, "rgb": [1, 2, 3] }])
        );
        // Written again, it is still there.
        assert!(write(&lib).contains("swatches"));
    }

    #[test]
    fn a_whole_file_is_refused_only_when_it_isnt_a_library_or_is_newer() {
        use LibraryError as E;
        let cases: Vec<(String, E)> = vec![
            (String::new(), E::NotALibrary),
            ("null".into(), E::NotALibrary),
            ("{}".into(), E::NotALibrary),
            ("[".repeat(100_000), E::NotALibrary),
            ("{\"locuslib\": 0}".into(), E::NotALibrary),
            ("{\"locuslib\": -1}".into(), E::NotALibrary),
            ("{\"locuslib\": 2, \"kinds\": {}}".into(), E::TooNew),
            ("{\"locuslib\": 1, \"kinds\": 5}".into(), E::NotALibrary),
            (" ".repeat(MAX_LIBRARY_BYTES + 1), E::TooLarge),
        ];
        for (text, want) in cases {
            assert_eq!(parse(&text).unwrap_err(), want);
        }
        // An empty library is a library.
        assert_eq!(parse("{\"locuslib\": 1}").unwrap().0, Library::default());
    }

    #[test]
    fn bad_items_are_skipped_and_counted_never_failing_the_rest() {
        let mut v: Value = serde_json::from_str(&write(&sample())).unwrap();
        let k = &mut v["kinds"];
        // Two bad gradients: a blank name, too few stops.
        let mut blank = serde_json::to_value(gradient(3, "x", 0)).unwrap();
        blank["name"] = "  ".into();
        let mut stops = serde_json::to_value(gradient(4, "y", 0)).unwrap();
        stops["gradient"]["stops"] = serde_json::json!([]);
        k["gradients"]
            .as_array_mut()
            .unwrap()
            .extend([blank, stops]);
        // A bundled brush's uid, a repeated one, and something else.
        k["brushes"].as_array_mut().unwrap().extend([
            serde_json::to_value(brush(5, "Bundled")).unwrap(),
            serde_json::to_value(brush(1000, "Again")).unwrap(),
            serde_json::json!("not a brush"),
        ]);
        // A machine with a bad id; a toolbar kind that isn't a list.
        k["machines"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::to_value(machine("Bad Id", "x")).unwrap());
        k["toolbar"] = serde_json::json!({ "create": [] });
        let (lib, skipped) = parse(&v.to_string()).unwrap();
        assert_eq!(lib.gradients, sample().gradients);
        assert_eq!(lib.brushes, sample().brushes);
        assert_eq!(lib.machines, sample().machines);
        assert!(lib.toolbar.is_empty());
        assert_eq!(
            skipped.0,
            BTreeMap::from([
                ("brushes", 3),
                ("gradients", 2),
                ("machines", 1),
                ("toolbar", 1),
            ])
        );
        assert_eq!(
            skipped.sentences()[0],
            "3 brushes were not valid and were left out."
        );
    }

    #[test]
    fn counts_past_the_limit_are_left_out() {
        let lib = Library {
            gradients: (1..=MAX_GRADIENTS as u64 + 3)
                .map(|u| gradient(u, "g", 0))
                .collect(),
            ..Library::default()
        };
        let (back, skipped) = parse(&write(&lib)).unwrap();
        assert_eq!(back.gradients.len(), MAX_GRADIENTS);
        assert_eq!(skipped.0["gradients"], 3);
    }

    #[test]
    fn names_with_control_characters_are_not_valid() {
        assert!(!gradient(1, "a\u{7}b", 0).check());
        assert!(!gradient(1, &"n".repeat(MAX_NAME + 1), 0).check());
        assert!(gradient(1, &"n".repeat(MAX_NAME), 0).check());
    }

    // --- Merging (§5) --------------------------------------------------------

    fn import(ours: &Library, theirs: &Library, choices: &[Choice]) -> (ImportPlan, Imported) {
        let plan = plan_import(ours, theirs, &LibKind::ALL);
        let done = apply_import(ours, theirs, &plan, choices);
        (plan, done)
    }

    #[test]
    fn an_import_lists_new_and_clashing_items_and_hides_ones_already_there() {
        let ours = sample();
        let mut theirs = sample();
        theirs.gradients[1] = gradient(2, "Sea", 90); // same uid, other colours
        theirs.gradients.push(gradient(9, "sunset ", 5)); // same name, other uid
        theirs.gradients.push(gradient(10, "Dawn", 7)); // new
        let plan = plan_import(&ours, &theirs, &LibKind::ALL);
        // Sunset, the brush, the machine and the toolbar group are the same.
        assert_eq!(plan.already, 5);
        let fates: Vec<_> = plan
            .items
            .iter()
            .map(|i| (i.name.as_str(), i.fate))
            .collect();
        assert_eq!(
            fates,
            [
                (
                    "Sea",
                    Fate::Clash {
                        ours: 1,
                        by_name: false
                    }
                ),
                (
                    "sunset ",
                    Fate::Clash {
                        ours: 0,
                        by_name: true
                    }
                ),
                ("Dawn", Fate::New),
            ]
        );
    }

    #[test]
    fn keep_both_is_the_default_and_never_replaces() {
        let ours = sample();
        let theirs = Library {
            gradients: vec![gradient(2, "Sea", 90), gradient(10, "Dawn", 7)],
            ..Library::default()
        };
        let (_, done) = import(&ours, &theirs, &[]);
        let g = &done.library.gradients;
        assert_eq!(done.added, 2);
        assert_eq!(done.replaced, 0);
        // The library's own are untouched, in place.
        assert_eq!(g[..2], ours.gradients[..]);
        // The clash came in beside it, under a new uid and name.
        assert_eq!(g[2].name, "Sea (2)");
        assert!(g[2].uid != 2 && g[2].uid != 10);
        assert_eq!(g[2].gradient, theirs.gradients[0].gradient);
        assert_eq!(g[3], theirs.gradients[1]);
        // Written and read, it is a valid library.
        assert_eq!(parse(&write(&done.library)).unwrap().0, done.library);
    }

    #[test]
    fn replace_keeps_the_librarys_key_so_documents_follow() {
        let ours = sample();
        let theirs = Library {
            machines: vec![machine("their-laser", "My laser")],
            gradients: vec![gradient(2, "Sea", 90)],
            ..Library::default()
        };
        let (plan, done) = import(&ours, &theirs, &[Choice::Replace, Choice::Replace]);
        assert_eq!(plan.items.len(), 2);
        assert_eq!(done.replaced, 2);
        assert_eq!(done.library.machines.len(), 1);
        assert_eq!(done.library.machines[0].id, "my-laser");
        assert_eq!(done.library.gradients[1], gradient(2, "Sea", 90));
    }

    #[test]
    fn skip_leaves_the_library_as_it_was() {
        let ours = sample();
        let theirs = Library {
            gradients: vec![gradient(2, "Sea", 90), gradient(10, "Dawn", 7)],
            ..Library::default()
        };
        let (_, done) = import(&ours, &theirs, &[Choice::Skip, Choice::Skip]);
        assert_eq!(done.library, ours);
        assert_eq!(done.added + done.replaced, 0);
    }

    /// A preset's id in a file is dropped: it would shadow the preset.
    #[test]
    fn a_machine_with_a_presets_id_is_left_out() {
        let lib = Library {
            machines: vec![crate::profile::presets()[0].clone()],
            ..Library::default()
        };
        let (back, skipped) = parse(&write(&lib)).unwrap();
        assert!(back.machines.is_empty());
        assert_eq!(skipped.total(), 1);
    }

    /// A library is shared, so a machine profile in it must hold nothing
    /// that belongs to one computer: no port, path, address or token. A new
    /// field fails here until someone has checked that (#571).
    #[test]
    fn a_machine_profile_holds_nothing_of_one_computer() {
        use crate::profile::{Bed, Defaults, MachineKind, Origin, ProfileUnits};
        // Every field is named, so a new one doesn't compile either.
        let p = MachineProfile {
            id: "mine".into(),
            name: "Mine".into(),
            format: "svg".into(),
            units: ProfileUnits::Mm,
            machine: MachineKind::Laser,
            colours: BTreeMap::new(),
            bed: Some(Bed {
                width_mm: 300.0,
                height_mm: 200.0,
                origin: Origin::default(),
            }),
            defaults: Defaults::default(),
            hairlines: BTreeMap::new(),
        };
        let v = serde_json::to_value(&p).unwrap();
        let mut keys: Vec<&str> = Vec::new();
        for part in [&v, &v["bed"], &v["defaults"]] {
            keys.extend(part.as_object().unwrap().keys().map(String::as_str));
        }
        keys.sort_unstable();
        let checked = [
            "bed",
            "blade_offset_mm",
            "colours",
            "defaults",
            "format",
            "hairlines",
            "height_mm",
            "id",
            "kerf_mm",
            "machine",
            "name",
            "origin",
            "pen_width_mm",
            "units",
            "width_mm",
        ];
        assert_eq!(keys, checked);
    }

    #[test]
    fn a_toolbar_group_cant_be_kept_twice() {
        let ours = sample();
        let theirs = Library {
            toolbar: vec![ToolbarGroup {
                group: "create".into(),
                pins: vec!["sketch.arc".into()],
            }],
            ..Library::default()
        };
        let (plan, done) = import(&ours, &theirs, &[Choice::KeepBoth]);
        assert!(!plan.items[0].can_keep_both);
        assert_eq!(done.library, ours, "keep both can't apply: nothing added");
    }

    #[test]
    fn a_full_kind_takes_no_more_and_says_how_many() {
        let ours = Library {
            gradients: (1..=MAX_GRADIENTS as u64)
                .map(|u| gradient(u, &format!("G{u}"), 0))
                .collect(),
            ..Library::default()
        };
        let theirs = Library {
            gradients: vec![gradient(9000, "New", 1), gradient(9001, "Newer", 2)],
            ..Library::default()
        };
        let (_, done) = import(&ours, &theirs, &[]);
        assert_eq!(done.full, 2);
        assert_eq!(done.library.gradients.len(), MAX_GRADIENTS);
    }

    #[test]
    fn a_subset_holds_only_the_chosen_kinds() {
        let mut lib = sample();
        lib.other.insert("swatches".into(), serde_json::json!([]));
        let sub = subset(&lib, &[LibKind::Gradients]);
        assert_eq!(sub.gradients, lib.gradients);
        assert!(sub.brushes.is_empty() && sub.machines.is_empty() && sub.toolbar.is_empty());
        assert!(sub.other.is_empty());
    }

    #[test]
    fn a_brush_file_reads_as_a_library_of_its_brushes() {
        let b = vec![brush(1000, "Mine"), brush(1001, "Yours")];
        let text = crate::brushes::write(&b).unwrap();
        let (lib, skipped) = from_brush_file(&text).unwrap();
        assert!(skipped.is_empty());
        assert_eq!(lib.brushes, b);
        assert!(from_brush_file("{}").is_err());
    }

    #[test]
    fn free_names_stay_within_the_limit() {
        let long = "x".repeat(MAX_NAME);
        let n = free_name(&long, std::slice::from_ref(&long), MAX_NAME);
        assert_eq!(n.chars().count(), MAX_NAME);
        assert!(n.ends_with(" (2)"));
    }

    #[test]
    fn a_change_on_one_side_wins_over_no_change() {
        let base = sample();
        let mut ours = base.clone();
        ours.gradients[0].name = "Dusk".into();
        let mut theirs = base.clone();
        theirs.brushes.push(brush(1001, "Theirs"));
        theirs.machines.clear();
        let m = merge(&base, &ours, &theirs);
        assert_eq!(m.gradients[0].name, "Dusk");
        assert_eq!(m.brushes.len(), 2);
        assert!(m.machines.is_empty(), "deleted there, unchanged here");
    }

    #[test]
    fn both_changing_one_item_keeps_both() {
        let base = sample();
        let mut ours = base.clone();
        ours.gradients[0] = gradient(1, "Sunset", 50);
        ours.machines[0].name = "Laser here".into();
        let mut theirs = base.clone();
        theirs.gradients[0] = gradient(1, "Sunset", 99);
        theirs.machines[0].name = "Laser there".into();
        let m = merge(&base, &ours, &theirs);
        assert_eq!(m.gradients.len(), 3);
        assert_eq!(m.gradients[0], theirs.gradients[0]);
        let mine = m.gradients.last().unwrap();
        assert_eq!(mine.name, "Sunset (this computer)");
        assert_eq!(mine.gradient, ours.gradients[0].gradient);
        assert_eq!(mine.uid, 3);
        // A machine keeps theirs' id; ours gets another.
        assert_eq!(m.machines[0].id, "my-laser");
        assert_eq!(m.machines[1].id, "my-laser-here");
        assert_eq!(m.machines[1].name, "Laser here (this computer)");
        assert!(m.machines[1].validate().is_ok());
    }

    #[test]
    fn deleted_here_but_changed_there_is_kept() {
        let base = sample();
        let mut ours = base.clone();
        ours.brushes.clear();
        let mut theirs = base.clone();
        theirs.brushes[0].name = "Renamed".into();
        assert_eq!(merge(&base, &ours, &theirs).brushes, theirs.brushes);
        // And the other way round.
        assert_eq!(merge(&base, &theirs, &ours).brushes, theirs.brushes);
    }

    #[test]
    fn a_toolbar_group_changed_on_both_keeps_this_computers() {
        let base = sample();
        let mut ours = base.clone();
        ours.toolbar[0].pins.pop();
        let mut theirs = base.clone();
        theirs.toolbar[0].pins.push("sketch.arc".into());
        assert_eq!(merge(&base, &ours, &theirs).toolbar, ours.toolbar);
    }

    #[test]
    fn unknown_kinds_merge_as_a_whole() {
        let base = sample();
        let mut theirs = base.clone();
        theirs
            .other
            .insert("swatches".into(), serde_json::json!([1]));
        assert_eq!(
            merge(&base, &base, &theirs).other["swatches"],
            serde_json::json!([1])
        );
    }

    /// Read and write times at the limits (ADR 0020 "Measurements"): run
    /// with `cargo test --release -p locus-export library_at_the_limits --
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn library_at_the_limits() {
        let big = crate::brushes::starters()
            .into_iter()
            .max_by_key(|b| serde_json::to_string(b).unwrap().len())
            .unwrap();
        let lib = Library {
            gradients: (1..=MAX_GRADIENTS as u64)
                .map(|u| gradient(u, "g", 0))
                .collect(),
            brushes: (0..crate::brushes::MAX_LIBRARY_BRUSHES as u64)
                .map(|u| Brush {
                    uid: 1000 + u,
                    ..big.clone()
                })
                .collect(),
            machines: (0..MAX_MACHINES)
                .map(|i| machine(&format!("m{i}"), "m"))
                .collect(),
            ..Library::default()
        };
        let t = std::time::Instant::now();
        let text = write(&lib);
        let w = t.elapsed();
        let t = std::time::Instant::now();
        let (back, _) = parse(&text).unwrap();
        let r = t.elapsed();
        assert_eq!(back, lib);
        println!(
            "library at the limits: {} bytes, write {w:?}, read {r:?}",
            text.len()
        );
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        /// A library of up to 6 gradients drawn from 8 uids and 3 colours.
        fn lib() -> impl Strategy<Value = Library> {
            proptest::collection::btree_map(1u64..9, 0u8..3, 0..6).prop_map(|m| Library {
                gradients: m
                    .into_iter()
                    .map(|(u, c)| gradient(u, "g", c * 100))
                    .collect(),
                ..Library::default()
            })
        }

        proptest! {
            /// No change on one side gives the other; the same change on
            /// both gives that change.
            #[test]
            fn merging_with_no_change_takes_the_other(b in lib(), x in lib()) {
                prop_assert_eq!(merge(&b, &b, &x), x.clone());
                prop_assert_eq!(merge(&b, &x, &b), x.clone());
                prop_assert_eq!(merge(&b, &x, &x), x);
            }

            /// No change is lost: every gradient either side changed or added
            /// is in the result (under its own uid or kept beside). One a side
            /// left as it was may give way to the other side's change.
            #[test]
            fn nothing_changed_is_lost(b in lib(), o in lib(), t in lib()) {
                let m = merge(&b, &o, &t);
                let has = |g: &LibGradient| m.gradients.iter().any(|x| x.gradient == g.gradient);
                for side in [&o, &t] {
                    for g in &side.gradients {
                        let was = b.gradients.iter().find(|x| x.uid == g.uid);
                        if was == Some(g) {
                            continue;
                        }
                        prop_assert!(has(g), "lost {:?}", g);
                    }
                }
                // Keys stay unique.
                let uids: BTreeSet<u64> = m.gradients.iter().map(|g| g.uid).collect();
                prop_assert_eq!(uids.len(), m.gradients.len());
            }

            /// Any text is read or refused, never panicked on.
            #[test]
            fn an_import_never_loses_or_replaces_unasked(o in lib(), t in lib()) {
                let plan = plan_import(&o, &t, &LibKind::ALL);
                let skip = vec![Choice::Skip; plan.items.len()];
                prop_assert_eq!(&apply_import(&o, &t, &plan, &skip).library, &o);
                let done = apply_import(&o, &t, &plan, &[]);
                // Every item of the library is still there, unchanged.
                prop_assert_eq!(&done.library.gradients[..o.gradients.len()], &o.gradients[..]);
                prop_assert_eq!(&done.library.brushes[..o.brushes.len()], &o.brushes[..]);
                prop_assert_eq!(done.replaced, 0);
                // And the result is a valid library with unique keys.
                let (back, skipped) = parse(&write(&done.library)).unwrap();
                prop_assert!(skipped.is_empty());
                prop_assert_eq!(back, done.library);
            }

            #[test]
            fn any_text_is_read_or_refused(s in ".{0,200}") {
                let _ = parse(&s);
                let _ = parse(&format!("{{\"locuslib\":1,\"kinds\":{{\"brushes\":[{s}]}}}}"));
            }
        }
    }
}
