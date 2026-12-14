// SPDX-License-Identifier: AGPL-3.0-or-later
//! The live user library (#571 step 2, ADR 0020): where `library.locuslib`
//! is kept, the move of gradient presets and brushes out of the settings,
//! backups, and merging with another Locus that shares the file.
//!
//! The library in use is `Settings::library`; this module reads it in,
//! writes it out when it changes, and merges what another computer (or a
//! second Locus) wrote meanwhile (`library::merge`, ADR 0020 §5).
//!
//! The settings' own `gradient_presets` and `brushes` are left as they were
//! at the move (frozen, not deleted), so an older Locus still finds the
//! state from before the upgrade. Until the move has worked, the settings
//! stay the home of both and edits go there.
//!
//! Nothing here logs a path or anything from the file.

use locus_export::library::{self, Library};

use crate::settings::{GradientPreset, Settings};

/// Kept copies of the library: the one before each write becomes
/// `backup-1`, and the older ones move down, to this many.
pub const BACKUPS: usize = 5;

/// The kinds moved out of the settings in this step. Machines and toolbar
/// pins follow in step 4, added to this list the same way.
pub const MOVED_KINDS: [&str; 2] = ["gradients", "brushes"];

/// The names a [`Store`] knows. Each store maps them to a file or a key.
pub const LIBRARY: &str = "library";
pub const SETTINGS_BACKUP: &str = "settings-before-library";

#[must_use]
pub fn backup(n: usize) -> String {
    format!("backup-{n}")
}

/// Text kept under a name: the data folder on desktop, `localStorage` on
/// the web, memory in tests. Errors say why in words the user can read,
/// without a path.
pub trait Store {
    /// `Ok(None)` when nothing is kept under `name`.
    fn read(&self, name: &str) -> Result<Option<String>, String>;
    fn write(&mut self, name: &str, text: &str) -> Result<(), String>;
}

/// Files in Locus's data folder, beside `fonts/` and `plugins/`.
#[cfg(not(target_arch = "wasm32"))]
pub struct FileStore {
    dir: std::path::PathBuf,
    /// Make the folder when it isn't there: Locus's own only. One the user
    /// chose may be a drive that isn't mounted (ADR 0020 §4).
    make: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileStore {
    /// The store in Locus's data folder (`--data-dir` or the default).
    #[must_use]
    pub fn in_data_folder() -> Option<Self> {
        crate::data_dir::dir().map(|dir| Self { dir, make: true })
    }

    /// The store in a folder the user chose, never made when missing.
    #[must_use]
    pub fn existing(dir: std::path::PathBuf) -> Self {
        Self { dir, make: false }
    }

    #[must_use]
    pub fn folder_exists(&self) -> bool {
        self.dir.is_dir()
    }

    #[must_use]
    pub fn file_name(name: &str) -> String {
        match name {
            LIBRARY => "library.locuslib".to_owned(),
            SETTINGS_BACKUP => "settings.before-library.json".to_owned(),
            other => format!("library.{other}.locuslib"),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Store for FileStore {
    fn read(&self, name: &str) -> Result<Option<String>, String> {
        use std::io::Read as _;
        let path = self.dir.join(Self::file_name(name));
        let file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("the library file can't be read ({})", e.kind())),
        };
        // Never read more than a library may hold (untrusted input).
        let limit = library::MAX_LIBRARY_BYTES as u64 + 1;
        let mut bytes = Vec::new();
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("the library file can't be read ({})", e.kind()))?;
        if bytes.len() > library::MAX_LIBRARY_BYTES {
            return Err(library::LibraryError::TooLarge.to_string());
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| library::LibraryError::NotALibrary.to_string())
    }

    fn write(&mut self, name: &str, text: &str) -> Result<(), String> {
        if self.make {
            std::fs::create_dir_all(&self.dir)
                .map_err(|e| format!("the data folder can't be made ({})", e.kind()))?;
        }
        crate::file_io::write_atomic(&self.dir.join(Self::file_name(name)), text.as_bytes())
    }
}

/// `localStorage`, beside eframe's own keys.
#[cfg(target_arch = "wasm32")]
pub struct WebStore;

/// The `localStorage` key for a store name.
#[cfg(any(target_arch = "wasm32", test))]
#[must_use]
pub fn web_key(name: &str) -> String {
    match name {
        LIBRARY => "locus.library.v1".to_owned(),
        SETTINGS_BACKUP => format!("{}.before-library", crate::settings::SETTINGS_KEY),
        other => format!("locus.library.{other}"),
    }
}

#[cfg(target_arch = "wasm32")]
impl Store for WebStore {
    fn read(&self, name: &str) -> Result<Option<String>, String> {
        Ok(eframe::web::storage::local_storage_get(&web_key(name)))
    }

    fn write(&mut self, name: &str, text: &str) -> Result<(), String> {
        // localStorage reports no error here (a full quota only logs); the
        // read-back after the move and the next read catch a lost write.
        eframe::web::storage::local_storage_set(&web_key(name), text);
        Ok(())
    }
}

/// The platform's store, if there is somewhere to keep the library.
#[must_use]
pub fn platform_store() -> Option<Box<dyn Store>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        FileStore::in_data_folder().map(|s| Box::new(s) as Box<dyn Store>)
    }
    #[cfg(target_arch = "wasm32")]
    {
        Some(Box::new(WebStore))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Home {
    /// The move hasn't worked yet: the settings keep gradients and brushes.
    Settings,
    /// The library file is the home.
    Live,
    /// The file can't be used (not a library, too new, too large,
    /// unreadable). It is never written; what Locus last had is used.
    Blocked,
}

/// The library file as this Locus last read or wrote it, and what to do
/// with changes.
pub struct LibraryState {
    store: Option<Box<dyn Store>>,
    home: Home,
    /// What the file held when last read or written: the merge base.
    base: Library,
    /// A library that couldn't be written: not tried again until it changes.
    failed: Option<Library>,
    /// Said once, then taken by the app for the status bar.
    notice: Option<String>,
    said: Option<String>,
    /// The file was gone at start, and was made again from the settings.
    missing: bool,
}

impl LibraryState {
    /// Reads the library at start, moving gradients and brushes out of the
    /// settings the first time (ADR 0020 §6). `settings_json` is the
    /// settings as stored, kept once as a backup before anything moves.
    pub fn start(
        store: Option<Box<dyn Store>>,
        settings: &mut Settings,
        settings_json: Option<&str>,
    ) -> Self {
        let mut s = Self {
            store,
            home: Home::Settings,
            base: Library::default(),
            failed: None,
            notice: None,
            said: None,
            missing: false,
        };
        let moved = MOVED_KINDS
            .iter()
            .all(|k| settings.library_moved.iter().any(|m| m == k));
        if moved {
            s.open(settings);
        } else {
            s.migrate(settings, settings_json);
        }
        s
    }

    /// The library has moved: read it.
    fn open(&mut self, settings: &mut Settings) {
        match self.read() {
            Ok(Some(lib)) => {
                settings.library = lib.clone();
                self.base = lib;
                self.home = Home::Live;
            }
            Ok(None) => {
                // No file although the settings say it moved: deleted, or the
                // settings were copied to another computer without it. The
                // settings still hold what moved (frozen at the move), so move
                // it again rather than start empty.
                self.missing = true;
                self.migrate(settings, None);
                if self.home == Home::Live {
                    self.say(
                        "The library file was missing, so gradients and brushes \
                         were moved to it again from the settings."
                            .to_owned(),
                    );
                }
            }
            Err(why) => {
                // Use the settings as they were at the move, read only.
                settings.library = from_settings(settings);
                self.base = settings.library.clone();
                self.home = Home::Blocked;
                self.say(format!(
                    "The library can't be used: {why}. Changes aren't saved."
                ));
            }
        }
    }

    /// The first start with a library: build it from the settings, merge
    /// it into a file already there, write, read back and compare.
    fn migrate(&mut self, settings: &mut Settings, settings_json: Option<&str>) {
        let built = from_settings(settings);
        settings.library = built.clone();
        self.base = built.clone();
        let Some(store) = self.store.as_mut() else {
            return;
        };
        // The settings as they were before the move, kept once.
        if let Some(json) = settings_json
            && matches!(store.read(SETTINGS_BACKUP), Ok(None))
        {
            let _ = store.write(SETTINGS_BACKUP, json);
        }
        let there = match self.read() {
            Ok(there) => there,
            Err(why) => {
                self.say(format!(
                    "The library can't be used: {why}. Gradients and brushes stay in the settings."
                ));
                return;
            }
        };
        // A shared folder or a second computer: both add (ADR 0020 §5).
        let lib = match there {
            Some(there) => library::merge(&Library::default(), &built, &there),
            None => built,
        };
        let checked = self.write_rotated(&lib).and_then(|()| match self.read() {
            Ok(Some(back)) if back == lib => Ok(()),
            Ok(_) => Err("what was written didn't read back the same".to_owned()),
            Err(why) => Err(why),
        });
        match checked {
            Ok(()) => {
                settings.library = lib.clone();
                self.base = lib;
                self.home = Home::Live;
                for k in MOVED_KINDS {
                    if !settings.library_moved.iter().any(|m| m == k) {
                        settings.library_moved.push(k.to_owned());
                    }
                }
            }
            Err(why) => self.say(format!(
                "Gradients and brushes couldn't move to the library ({why}). \
                 They stay in the settings; Locus tries again next start."
            )),
        }
    }

    /// The window got focus back: another Locus may have changed the file.
    pub fn refresh(&mut self, settings: &mut Settings) {
        if self.home == Home::Settings {
            return;
        }
        match self.read() {
            Ok(Some(theirs)) => {
                if theirs != self.base {
                    settings.library = library::merge(&self.base, &settings.library, &theirs);
                    self.base = theirs;
                }
                self.home = Home::Live;
                self.failed = None;
            }
            // Gone: write ours again.
            Ok(None) if self.home == Home::Live => self.base = Library::default(),
            Ok(None) => {}
            Err(why) => {
                if self.home == Home::Live {
                    self.say(format!(
                        "The library can't be used: {why}. Changes aren't saved."
                    ));
                }
                self.home = Home::Blocked;
            }
        }
    }

    /// Writes the library if it changed, merging first with anything
    /// written meanwhile. Called every frame; cheap when nothing changed.
    pub fn save(&mut self, settings: &mut Settings) {
        if settings.library == self.base || self.failed.as_ref() == Some(&settings.library) {
            return;
        }
        match self.home {
            Home::Blocked => {}
            Home::Settings => {
                // Not moved yet: the settings keep it, as before.
                settings.brushes.clone_from(&settings.library.brushes);
                settings.gradient_presets = settings
                    .library
                    .gradients
                    .iter()
                    .map(|g| GradientPreset {
                        name: g.name.clone(),
                        gradient: g.gradient.clone(),
                        with_type: g.with_type,
                    })
                    .collect();
                self.base = settings.library.clone();
            }
            Home::Live => {
                match self.read() {
                    Ok(Some(theirs)) if theirs != self.base => {
                        settings.library = library::merge(&self.base, &settings.library, &theirs);
                    }
                    Ok(_) => {}
                    Err(why) => {
                        self.home = Home::Blocked;
                        self.say(format!(
                            "The library can't be used: {why}. Changes aren't saved."
                        ));
                        return;
                    }
                }
                match self.write_rotated(&settings.library) {
                    Ok(()) => {
                        self.base = settings.library.clone();
                        self.failed = None;
                    }
                    Err(why) => {
                        self.failed = Some(settings.library.clone());
                        self.say(format!("The library couldn't be saved: {why}."));
                    }
                }
            }
        }
    }

    /// A notice for the status bar, once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// Is the library file in use?
    #[must_use]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn is_live(&self) -> bool {
        self.home == Home::Live
    }

    /// Does the library file hold what is in use?
    #[must_use]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn saved(&self, settings: &Settings) -> bool {
        self.is_live() && self.base == settings.library
    }

    /// Was the library file gone at start?
    #[must_use]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn was_missing(&self) -> bool {
        self.missing
    }

    /// Keeps `lib` under `name` beside the library. Did it work?
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn keep(&mut self, name: &str, lib: &Library) -> bool {
        self.store
            .as_mut()
            .is_some_and(|s| s.write(name, &library::write(lib)).is_ok())
    }

    /// What [`Self::keep`] kept, if it is there and readable.
    #[must_use]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn kept(&self, name: &str) -> Option<Library> {
        let text = self.store.as_ref()?.read(name).ok()??;
        Some(library::parse(&text).ok()?.0)
    }

    /// A notice for something the user did or that changed, so it is said
    /// each time.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn say_again(&mut self, text: String) {
        self.notice = Some(text);
    }

    pub fn say(&mut self, text: String) {
        if self.said.as_ref() != Some(&text) {
            self.said = Some(text.clone());
            self.notice = Some(text);
        }
    }

    /// The file's library, `None` when there is none. A file that isn't a
    /// library (or is newer, or too large) is an error, never overwritten.
    fn read(&mut self) -> Result<Option<Library>, String> {
        let Some(store) = self.store.as_ref() else {
            return Ok(None);
        };
        let Some(text) = store.read(LIBRARY)? else {
            return Ok(None);
        };
        let (lib, skipped) = library::parse(&text).map_err(|e| e.to_string())?;
        if !skipped.is_empty() {
            self.say(format!("Library: {}", skipped.sentences().join(" ")));
        }
        Ok(Some(lib))
    }

    fn write_rotated(&mut self, lib: &Library) -> Result<(), String> {
        match self.store.as_mut() {
            Some(store) => write_rotated(store.as_mut(), lib),
            None => Err("there is no data folder".to_owned()),
        }
    }
}

/// Keeps the current file as `backup-1` (the older ones move down, to
/// [`BACKUPS`]), then writes `lib`.
pub fn write_rotated(store: &mut dyn Store, lib: &Library) -> Result<(), String> {
    if let Some(current) = store.read(LIBRARY)? {
        for n in (1..BACKUPS).rev() {
            if let Some(older) = store.read(&backup(n))? {
                store.write(&backup(n + 1), &older)?;
            }
        }
        store.write(&backup(1), &current)?;
    }
    store.write(LIBRARY, &library::write(lib))
}

/// The library the settings hold: their gradient presets (each given a
/// uid) and brushes. Nothing else in the settings reaches it.
#[must_use]
pub fn from_settings(settings: &Settings) -> Library {
    let mut gradients: Vec<library::LibGradient> = Vec::new();
    for p in &settings.gradient_presets {
        let uid = crate::settings::gradient_uid(p, &gradients);
        gradients.push(library::LibGradient {
            uid,
            name: p.name.clone(),
            with_type: p.with_type,
            gradient: p.gradient.clone(),
        });
    }
    Library {
        gradients,
        brushes: settings.brushes.clone(),
        ..Library::default()
    }
}

/// Text kept in memory, for tests.
#[cfg(test)]
#[derive(Default, Clone)]
pub struct MemStore {
    pub kept: std::rc::Rc<std::cell::RefCell<std::collections::BTreeMap<String, String>>>,
    /// Writes fail with this.
    pub refuse: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    /// Only writes under this name fail, not all.
    pub refuse_only: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    /// Reads of the library give this instead of what was written.
    pub garble: std::rc::Rc<std::cell::RefCell<bool>>,
}

#[cfg(test)]
impl Store for MemStore {
    fn read(&self, name: &str) -> Result<Option<String>, String> {
        if name == LIBRARY && *self.garble.borrow() {
            return Ok(Some(library::write(&Library::default())));
        }
        Ok(self.kept.borrow().get(name).cloned())
    }

    fn write(&mut self, name: &str, text: &str) -> Result<(), String> {
        let only = self.refuse_only.borrow();
        if let Some(why) = self.refuse.borrow().clone()
            && only.as_ref().is_none_or(|o| o == name)
        {
            return Err(why);
        }
        self.kept
            .borrow_mut()
            .insert(name.to_owned(), text.to_owned());
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use locus_doc::gradient::Gradient;
    use locus_export::library::LibGradient;

    fn mem() -> (MemStore, Option<Box<dyn Store>>) {
        let m = MemStore::default();
        (m.clone(), Some(Box::new(m)))
    }

    fn preset(name: &str) -> GradientPreset {
        GradientPreset {
            name: name.to_owned(),
            gradient: Gradient::linear_from([1, 2, 3]),
            with_type: false,
        }
    }

    fn brush(name: &str, uid: u64) -> locus_doc::Brush {
        let mut b = locus_export::brushes::starters()
            .into_iter()
            .next()
            .expect("a starter");
        b.name = name.to_owned();
        b.uid = uid;
        b
    }

    fn old_settings() -> Settings {
        Settings {
            gradient_presets: vec![preset("Sunset"), preset("Sea")],
            brushes: vec![brush("Mine", 1000)],
            ..Settings::default()
        }
    }

    fn file(m: &MemStore) -> Library {
        let text = m
            .kept
            .borrow()
            .get(LIBRARY)
            .cloned()
            .expect("a library file");
        library::parse(&text).expect("a library").0
    }

    fn names(lib: &Library) -> Vec<String> {
        let g = lib.gradients.iter().map(|g| g.name.clone());
        g.chain(lib.brushes.iter().map(|b| b.name.clone()))
            .collect()
    }

    #[test]
    fn the_first_start_moves_gradients_and_brushes_and_freezes_the_settings() {
        let (m, store) = mem();
        let mut s = old_settings();
        let json = s.to_json();
        let st = LibraryState::start(store, &mut s, json.as_deref());
        assert_eq!(st.home, Home::Live);
        assert_eq!(names(&file(&m)), ["Sunset", "Sea", "Mine"]);
        assert_eq!(s.library, file(&m));
        assert_eq!(s.library_moved, ["gradients", "brushes"]);
        assert_eq!(m.kept.borrow().get(SETTINGS_BACKUP), json.as_ref());
        // Old keys stay as they were, for an older Locus.
        assert_eq!(s.gradient_presets.len(), 2);
        assert_eq!(s.brushes.len(), 1);
        let uids: std::collections::BTreeSet<u64> =
            s.library.gradients.iter().map(|g| g.uid).collect();
        assert_eq!(uids.len(), 2, "each preset gets a uid of its own");
    }

    #[test]
    fn edits_after_the_move_go_to_the_file_not_the_settings() {
        let (m, store) = mem();
        let mut s = old_settings();
        let mut st = LibraryState::start(store, &mut s, None);
        s.library.brushes.clear();
        st.save(&mut s);
        assert!(file(&m).brushes.is_empty());
        assert_eq!(s.brushes.len(), 1, "frozen");
        // A second start reads the file, not the frozen settings.
        let mut again = s.clone();
        let _ = LibraryState::start(Some(Box::new(m.clone())), &mut again, None);
        assert!(again.library.brushes.is_empty());
    }

    #[test]
    fn a_failed_read_back_keeps_the_settings_home() {
        let (m, store) = mem();
        *m.garble.borrow_mut() = true;
        let mut s = old_settings();
        let mut st = LibraryState::start(store, &mut s, None);
        assert_eq!(st.home, Home::Settings);
        assert!(s.library_moved.is_empty(), "tried again next start");
        assert!(
            st.take_notice()
                .is_some_and(|n| n.contains("didn't read back"))
        );
    }

    #[test]
    fn a_failed_move_keeps_edits_in_the_settings_and_tries_again() {
        let (m, store) = mem();
        *m.refuse.borrow_mut() = Some("the disk is full".into());
        let mut s = old_settings();
        let mut st = LibraryState::start(store, &mut s, None);
        assert_eq!(st.home, Home::Settings);
        assert!(s.library_moved.is_empty());
        assert!(
            st.take_notice()
                .is_some_and(|n| n.contains("stay in the settings"))
        );
        // Edits meanwhile are kept in the settings, as before.
        s.library.gradients.retain(|g| g.name == "Sea");
        st.save(&mut s);
        assert_eq!(s.gradient_presets, vec![preset("Sea")]);
        // Next start it works.
        *m.refuse.borrow_mut() = None;
        let st = LibraryState::start(Some(Box::new(m.clone())), &mut s, None);
        assert_eq!(st.home, Home::Live);
        assert_eq!(names(&file(&m)), ["Sea", "Mine"]);
    }

    /// B6 regression: settings that say "moved" but no library file (deleted,
    /// or app settings copied to another folder or computer without it) must
    /// not start empty: the frozen settings are moved again, said once.
    #[test]
    fn a_missing_library_is_moved_again_from_the_settings() {
        let (m, store) = mem();
        let mut s = old_settings();
        let _ = LibraryState::start(store, &mut s, None);
        assert_eq!(s.library_moved, ["gradients", "brushes"]);
        // The settings travel without the library.
        let (fresh, store) = mem();
        let mut copied = s.clone();
        copied.library = Library::default();
        let mut st = LibraryState::start(store, &mut copied, None);
        assert_eq!(st.home, Home::Live);
        assert_eq!(names(&copied.library), ["Sunset", "Sea", "Mine"]);
        assert_eq!(file(&fresh), copied.library);
        assert_eq!(file(&fresh), file(&m));
        assert!(
            st.take_notice()
                .is_some_and(|n| n.contains("library file was missing"))
        );
        assert_eq!(st.take_notice(), None, "said once");
        // A later start finds the file and says nothing.
        let mut st = LibraryState::start(Some(Box::new(fresh.clone())), &mut copied, None);
        assert_eq!(st.take_notice(), None);
        assert_eq!(names(&copied.library), ["Sunset", "Sea", "Mine"]);
    }

    /// Moved settings, no library file and a refusing disk: the frozen
    /// settings are used, kept home, and the move is tried again.
    #[test]
    fn a_missing_library_that_cannot_be_written_keeps_the_settings() {
        let (_, store) = mem();
        let mut s = old_settings();
        let _ = LibraryState::start(store, &mut s, None);
        let (m, store) = mem();
        *m.refuse.borrow_mut() = Some("the disk is full".into());
        let mut st = LibraryState::start(store, &mut s, None);
        assert_eq!(st.home, Home::Settings);
        assert_eq!(names(&s.library), ["Sunset", "Sea", "Mine"]);
        assert!(
            st.take_notice()
                .is_some_and(|n| n.contains("stay in the settings"))
        );
    }

    #[test]
    fn a_second_computer_adds_to_the_library_already_there() {
        let (m, store) = mem();
        let mut first = old_settings();
        let _ = LibraryState::start(store, &mut first, None);
        let mut second = Settings {
            gradient_presets: vec![preset("Forest"), preset("Sea")],
            brushes: vec![brush("Theirs", 1000)],
            ..Settings::default()
        };
        let _ = LibraryState::start(Some(Box::new(m.clone())), &mut second, None);
        let lib = file(&m);
        let g: Vec<&str> = lib.gradients.iter().map(|g| g.name.as_str()).collect();
        // The same preset on both is one item; a different one is added.
        assert_eq!(g, ["Sunset", "Sea", "Forest"]);
        // Two different brushes that happen to share a uid are both kept.
        assert_eq!(lib.brushes.len(), 2);
        assert_eq!(second.library, lib);
    }

    #[test]
    fn a_change_written_meanwhile_is_merged_on_save() {
        let (m, store) = mem();
        let mut a = old_settings();
        let mut sa = LibraryState::start(store, &mut a, None);
        let mut b = a.clone();
        let mut sb = LibraryState::start(Some(Box::new(m.clone())), &mut b, None);
        // B deletes Sunset; A, not knowing, adds a preset.
        b.library.gradients.retain(|g| g.name != "Sunset");
        sb.save(&mut b);
        assert!(a.keep_gradient("Dusk", &Gradient::linear_from([1, 2, 3]), true));
        sa.save(&mut a);
        assert_eq!(names(&file(&m)), ["Sea", "Dusk", "Mine"]);
        assert_eq!(a.library, file(&m));
    }

    #[test]
    fn focus_reads_the_file_again_and_merges() {
        let (m, store) = mem();
        let mut a = old_settings();
        let mut sa = LibraryState::start(store, &mut a, None);
        let mut b = a.clone();
        let mut sb = LibraryState::start(Some(Box::new(m.clone())), &mut b, None);
        b.library.brushes.clear();
        sb.save(&mut b);
        a.library.gradients.retain(|g| g.name != "Sea");
        sa.refresh(&mut a);
        assert_eq!(names(&a.library), ["Sunset"], "both changes");
        sa.save(&mut a);
        assert_eq!(file(&m), a.library);
    }

    #[test]
    fn backups_rotate_to_five() {
        let (m, store) = mem();
        let mut s = old_settings();
        let mut st = LibraryState::start(store, &mut s, None);
        for i in 0..8 {
            assert!(s.keep_gradient(&format!("G{i}"), &Gradient::linear_from([1, 2, 3]), false));
            st.save(&mut s);
        }
        let kept = m.kept.borrow();
        assert!(kept.contains_key(&backup(BACKUPS)));
        assert!(!kept.contains_key(&backup(BACKUPS + 1)));
        let names_in = |k: &str| names(&library::parse(&kept[k]).unwrap().0);
        // backup-1 is the file before the last write.
        assert!(names_in(&backup(1)).contains(&"G6".to_owned()));
        assert!(!names_in(&backup(1)).contains(&"G7".to_owned()));
        assert!(!names_in(&backup(5)).contains(&"G3".to_owned()));
    }

    #[test]
    fn a_file_that_is_not_a_library_is_never_overwritten() {
        for bad in ["not json", r#"{"locuslib": 99, "kinds": {}}"#] {
            let (m, store) = mem();
            m.kept.borrow_mut().insert(LIBRARY.into(), bad.into());
            let mut s = old_settings();
            let mut st = LibraryState::start(store, &mut s, None);
            assert_eq!(st.home, Home::Settings, "not moved");
            s.library.brushes.clear();
            st.save(&mut s);
            assert_eq!(m.kept.borrow()[LIBRARY], bad);
            assert!(st.take_notice().is_some());
            // After a move, a file gone bad is left alone too.
            let (m, store) = mem();
            let mut s = old_settings();
            let mut st = LibraryState::start(store, &mut s, None);
            m.kept.borrow_mut().insert(LIBRARY.into(), bad.into());
            s.library.brushes.clear();
            st.save(&mut s);
            assert_eq!(m.kept.borrow()[LIBRARY], bad);
            assert!(
                st.take_notice()
                    .is_some_and(|n| n.contains("can't be used"))
            );
            let mut s2 = s.clone();
            let _ = LibraryState::start(Some(Box::new(m.clone())), &mut s2, None);
            assert_eq!(m.kept.borrow()[LIBRARY], bad);
        }
    }

    #[test]
    fn skipped_items_are_one_notice() {
        let (m, store) = mem();
        let bad = r#"{"locuslib":1,"kinds":{"brushes":[{"uid":"x"},{"no":1}]}}"#;
        m.kept.borrow_mut().insert(LIBRARY.into(), bad.into());
        let mut s = Settings::default();
        let mut st = LibraryState::start(store, &mut s, None);
        let n = st.take_notice().expect("a notice");
        assert!(n.contains("2 brushes"), "{n}");
        assert!(st.take_notice().is_none(), "once");
    }

    #[test]
    fn nothing_else_in_the_settings_reaches_the_library() {
        const MARK: &str = "MARKER-not-for-the-library";
        let (m, store) = mem();
        let mut s = old_settings();
        s.profiles = locus_export::profile::presets()
            .into_iter()
            .take(1)
            .map(|mut p| {
                p.id = MARK.into();
                p.name = MARK.into();
                p
            })
            .collect();
        s.library_moved = Vec::new();
        let json = s.to_json().expect("json");
        assert!(json.contains(MARK));
        let _ = LibraryState::start(store, &mut s, Some(&json));
        let text = m.kept.borrow()[LIBRARY].clone();
        assert!(!text.contains(MARK), "{text}");
        let lib = file(&m);
        assert!(lib.machines.is_empty() && lib.toolbar.is_empty() && lib.other.is_empty());
    }

    /// Settings as older builds stored them: presets from before #580 have
    /// no `with_type`, and there is no `library_moved` (ADR 0020 §7).
    #[test]
    fn settings_from_older_builds_move_too() {
        let mut v = serde_json::to_value(old_settings()).expect("json");
        for p in v["gradient_presets"].as_array_mut().expect("presets") {
            p.as_object_mut().expect("a preset").remove("with_type");
        }
        v.as_object_mut().expect("settings").remove("library_moved");
        let json = v.to_string();
        let mut s = Settings::from_json(&json);
        assert_eq!(s.gradient_presets.len(), 2);
        let (m, store) = mem();
        let st = LibraryState::start(store, &mut s, Some(&json));
        assert_eq!(st.home, Home::Live);
        assert_eq!(names(&file(&m)), ["Sunset", "Sea", "Mine"]);
        assert!(file(&m).gradients.iter().all(|g| !g.with_type));
    }

    #[test]
    fn without_a_data_folder_the_settings_stay_home() {
        let mut s = old_settings();
        let mut st = LibraryState::start(None, &mut s, None);
        assert_eq!(st.home, Home::Settings);
        s.library.brushes.clear();
        st.save(&mut s);
        assert!(s.brushes.is_empty());
    }

    #[test]
    fn web_keys() {
        assert_eq!(web_key(LIBRARY), "locus.library.v1");
        assert_eq!(web_key(&backup(3)), "locus.library.backup-3");
        assert_eq!(web_key(SETTINGS_BACKUP), "locus.settings.v1.before-library");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn file_names_and_a_real_folder() {
        assert_eq!(FileStore::file_name(LIBRARY), "library.locuslib");
        assert_eq!(
            FileStore::file_name(&backup(2)),
            "library.backup-2.locuslib"
        );
        let dir = std::env::temp_dir().join(format!("locus-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut f = FileStore {
            dir: dir.join("made"),
            make: true,
        };
        assert_eq!(f.read(LIBRARY), Ok(None));
        f.write(LIBRARY, "x").unwrap();
        assert_eq!(f.read(LIBRARY), Ok(Some("x".into())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole round on disk: move, edit, save, backup, start again.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_real_folder_moves_saves_and_backs_up() {
        let dir = std::env::temp_dir().join(format!("locus-lib-round-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = || {
            Some(Box::new(FileStore {
                dir: dir.clone(),
                make: true,
            }) as Box<dyn Store>)
        };
        let mut s = old_settings();
        let mut st = LibraryState::start(store(), &mut s, None);
        let home = st.home;
        assert_eq!(home, Home::Live, "{:?}", st.take_notice());
        assert!(s.keep_gradient("Added", &Gradient::linear_from([9, 9, 9]), false));
        st.save(&mut s);
        assert!(st.take_notice().is_none());
        assert!(dir.join("library.backup-1.locuslib").exists());
        let mut again = s.clone();
        let _ = LibraryState::start(store(), &mut again, None);
        assert!(again.library.gradients.iter().any(|g| g.name == "Added"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gradient_uids_are_stable_and_distinct() {
        let a = crate::settings::gradient_uid(&preset("A"), &[]);
        assert_eq!(a, crate::settings::gradient_uid(&preset("A"), &[]));
        let taken = [LibGradient {
            uid: a,
            name: "x".into(),
            with_type: false,
            gradient: Gradient::linear_from([1, 2, 3]),
        }];
        assert_ne!(crate::settings::gradient_uid(&preset("A"), &taken), a);
        assert_ne!(a, 0);
    }
}
