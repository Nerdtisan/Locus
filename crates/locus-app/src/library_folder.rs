// SPDX-License-Identifier: AGPL-3.0-or-later
//! The library in a folder the user chose, such as a cloud or network one
//! (#571 step 3, ADR 0020 §4 and §5). Desktop only.
//!
//! Locus always works from its own copy, the library in its data folder
//! ([`LibraryState`]), and keeps the folder's file in step with it. So a
//! folder that isn't there never stops Locus or empties the library:
//! changes stay in the copy and reach the folder when it is back.
//!
//! What the two last agreed on is kept beside the copy and is the merge
//! base, so a change or deletion made while the folder was away is told
//! apart from one made on another computer, also after a restart.
//!
//! The folder is only ever touched on a background thread: a network drive
//! that has gone can take many seconds to say so. Nothing here logs a path
//! or anything from the file.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use locus_export::library::{self, LibKind, Library};

use crate::library_store::{FileStore, LIBRARY, LibraryState, Store, write_rotated};
use crate::settings::Settings;

/// The library before another one took its place, kept beside Locus's copy.
pub const BEFORE_FOLDER: &str = "before-folder";

/// Changes wait this long for the next one before they go to the folder, so
/// dragging a value doesn't send a cloud folder a file per frame.
const SETTLE: Duration = Duration::from_secs(1);

/// How long closing Locus waits for the last change to reach the folder.
/// One that doesn't make it is in Locus's copy and goes at the next start.
const EXIT_WAIT: Duration = Duration::from_secs(3);

/// What to do in a folder.
enum Work {
    /// Is there a library, and can it be used?
    Look,
    /// Bring the file and `ours` together, from what they last agreed on.
    Sync { synced: Library, ours: Library },
    /// Put `ours` there: there is no library yet.
    Put { ours: Library },
    /// Put both together.
    Combine { ours: Library },
    /// Take the one there as it is.
    Use,
}

enum Done {
    Found(Option<Library>),
    /// What the folder's file holds now.
    Holds(Library),
}

/// What came back, with a sentence on items that were left out.
type Answer = Result<(Done, Option<String>), String>;

/// Does `work` in `store`'s folder, on the calling thread. A file that isn't
/// a library, or is newer than this Locus, is an error and never written.
fn run(store: &mut FileStore, work: Work) -> Answer {
    if !store.folder_exists() {
        return Err("the folder can't be found".to_owned());
    }
    let (there, left_out) = match store.read(LIBRARY)? {
        Some(text) => {
            let (lib, skipped) = library::parse(&text).map_err(|e| e.to_string())?;
            let left_out = (!skipped.is_empty())
                .then(|| format!("Library: {}", skipped.sentences().join(" ")));
            (Some(lib), left_out)
        }
        None => (None, None),
    };
    let holds = match (work, there) {
        (Work::Look, there) => return Ok((Done::Found(there), left_out)),
        // Never put ours in its place unasked: a cloud folder that hasn't
        // downloaded yet, or an empty mount point, looks just like this.
        (Work::Sync { .. } | Work::Combine { .. } | Work::Use, None) => {
            return Err("the library file isn't in it".to_owned());
        }
        (Work::Put { .. }, Some(_)) => {
            return Err("a library has just appeared in it; choose the folder again".to_owned());
        }
        (Work::Use, Some(theirs)) => theirs,
        (Work::Put { ours }, None) => {
            write_checked(store, &ours)?;
            ours
        }
        (Work::Sync { synced, ours }, Some(theirs)) => merged(store, &synced, &ours, theirs)?,
        (Work::Combine { ours }, Some(theirs)) => {
            merged(store, &Library::default(), &ours, theirs)?
        }
    };
    Ok((Done::Holds(holds), left_out))
}

fn merged(
    store: &mut FileStore,
    base: &Library,
    ours: &Library,
    theirs: Library,
) -> Result<Library, String> {
    let both = library::merge(base, ours, &theirs);
    if both != theirs {
        write_checked(store, &both)?;
    }
    Ok(both)
}

/// Writes `lib`, keeping the file before it as a backup, and reads it back.
fn write_checked(store: &mut FileStore, lib: &Library) -> Result<(), String> {
    write_rotated(store, lib).map_err(|_| "a file can't be written there".to_owned())?;
    let back = store.read(LIBRARY)?;
    if back
        .and_then(|t| library::parse(&t).ok())
        .map(|p| p.0)
        .as_ref()
        == Some(lib)
    {
        Ok(())
    } else {
        Err("what was written didn't read back the same".to_owned())
    }
}

/// How the folder is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Checking,
    Online,
    /// It can't be used now, and why.
    Away(String),
}

/// What a job was started for.
enum Purpose {
    Look,
    Sync,
    /// Start using this folder; the notice for when it works.
    Connect(&'static str),
}

struct Job {
    answer: Receiver<Answer>,
    purpose: Purpose,
    dir: PathBuf,
    /// The library as it was when the job started.
    sent: Library,
}

/// A library found in a folder the user picked: which one do they want?
struct Asking {
    dir: PathBuf,
    theirs: Library,
    left_out: Option<String>,
}

/// Where the library is, for Preferences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The library file's path.
    pub path: String,
    /// The state of the folder the user chose; `None` in Locus's own.
    pub chosen: Option<Link>,
}

pub struct LibraryFolder {
    /// The chosen folder; `None` for Locus's data folder alone.
    dir: Option<PathBuf>,
    link: Link,
    /// What the folder and Locus's copy last agreed on.
    synced: Library,
    job: Option<Job>,
    asking: Option<Asking>,
    /// The library as last seen, and since when, for [`SETTLE`].
    seen: Library,
    since: Instant,
    settle: Duration,
    /// The setting changed: store it now, not at the next autosave.
    store_now: bool,
    /// To draw again when a job is done.
    ctx: Option<egui::Context>,
}

/// The name the agreed library is kept under, one per folder. FNV-1a, which
/// stays the same from one version to the next.
fn synced_name(dir: &Path) -> String {
    let hash = dir
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("synced-{hash:016x}")
}

impl LibraryFolder {
    #[cfg(test)]
    pub(crate) fn ask_for_test(&mut self) {
        self.asking = Some(Asking {
            dir: PathBuf::new(),
            theirs: Library::default(),
            left_out: None,
        });
    }

    /// Takes up the chosen folder, if there is one. Locus's copy is in use
    /// already; the folder is looked at in the background.
    pub fn start(settings: &Settings, state: &LibraryState, ctx: Option<egui::Context>) -> Self {
        let dir = settings.library_folder.as_ref().map(PathBuf::from);
        let synced = match &dir {
            // Locus's copy was gone, so what is in use is only what the
            // settings had: no change of the user's. Take the folder's.
            Some(_) if state.was_missing() => settings.library.clone(),
            // With no record of what was agreed, nothing counts as deleted.
            Some(d) => state.kept(&synced_name(d)).unwrap_or_default(),
            None => Library::default(),
        };
        let mut s = Self {
            dir,
            link: Link::Checking,
            synced,
            job: None,
            asking: None,
            seen: settings.library.clone(),
            since: Instant::now(),
            settle: SETTLE,
            store_now: false,
            ctx,
        };
        s.refresh(settings, state);
        s
    }

    /// Looks at the folder again: at start, when Locus gets focus back,
    /// and on Try again.
    pub fn refresh(&mut self, settings: &Settings, state: &LibraryState) {
        if self.job.is_some() {
            return;
        }
        let Some(dir) = self.dir.clone() else {
            return;
        };
        if !state.is_live() {
            self.link = Link::Away("Locus's own copy of the library can't be used".to_owned());
            return;
        }
        let work = Work::Sync {
            synced: self.synced.clone(),
            ours: settings.library.clone(),
        };
        self.begin(Purpose::Sync, dir, work, settings);
    }

    fn begin(&mut self, purpose: Purpose, dir: PathBuf, work: Work, settings: &Settings) {
        let (send, answer) = std::sync::mpsc::channel();
        let mut store = FileStore::existing(dir.clone());
        let ctx = self.ctx.clone();
        let started = std::thread::Builder::new()
            .name("library-folder".to_owned())
            .spawn(move || {
                // Fails only when nobody waits: another folder was chosen.
                let _ = send.send(run(&mut store, work));
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            });
        // A thread that didn't start drops `send`: seen as a failed job.
        drop(started);
        self.job = Some(Job {
            answer,
            purpose,
            dir,
            sent: settings.library.clone(),
        });
    }

    /// Once a frame, after Locus's copy was saved: takes what came back, and
    /// sends changes to the folder once they have settled.
    pub fn update(&mut self, settings: &mut Settings, state: &mut LibraryState) {
        if let Some(job) = &self.job {
            let answer = match job.answer.try_recv() {
                Ok(a) => a,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("it couldn't be looked at".to_owned()),
            };
            self.take(answer, settings, state);
        }
        if settings.library != self.seen {
            self.seen.clone_from(&settings.library);
            self.since = Instant::now();
        }
        if self.unsent(settings, state) {
            let left = self.settle.saturating_sub(self.since.elapsed());
            if left.is_zero() {
                self.refresh(settings, state);
            } else if let Some(ctx) = &self.ctx {
                ctx.request_repaint_after(left);
            }
        }
    }

    /// Is there a change the folder doesn't have, and can it be sent?
    fn unsent(&self, settings: &Settings, state: &LibraryState) -> bool {
        self.job.is_none()
            && self.dir.is_some()
            && self.link == Link::Online
            && state.is_live()
            && settings.library != self.synced
    }

    fn take(&mut self, answer: Answer, settings: &mut Settings, state: &mut LibraryState) {
        let Some(job) = self.job.take() else {
            return;
        };
        let (done, left_out) = match answer {
            Ok(a) => a,
            Err(why) => {
                match job.purpose {
                    Purpose::Sync => self.away(why, state),
                    Purpose::Look | Purpose::Connect(_) => state.say_again(format!(
                        "That folder can't be used for the library: {why}. Nothing was changed."
                    )),
                }
                return;
            }
        };
        match (job.purpose, done) {
            (Purpose::Look, Done::Found(None)) => {
                let ours = settings.library.clone();
                let purpose = Purpose::Connect("The library is in the chosen folder now");
                self.begin(purpose, job.dir, Work::Put { ours }, settings);
            }
            (Purpose::Look, Done::Found(Some(theirs))) => {
                if theirs == settings.library {
                    let purpose = Purpose::Connect("Locus uses that folder's library now");
                    self.begin(purpose, job.dir, Work::Use, settings);
                } else {
                    self.asking = Some(Asking {
                        dir: job.dir,
                        theirs,
                        left_out,
                    });
                }
            }
            (Purpose::Sync, Done::Holds(lib)) => {
                let was_away = matches!(self.link, Link::Away(_));
                self.agree(lib, &job.sent, settings, state);
                if was_away {
                    state
                        .say_again("The library's folder is back, and has your changes".to_owned());
                }
                if let Some(n) = left_out {
                    state.say(n);
                }
            }
            (Purpose::Connect(notice), Done::Holds(lib)) => {
                settings.library_folder = Some(job.dir.to_string_lossy().into_owned());
                self.dir = Some(job.dir);
                self.store_now = true;
                self.agree(lib, &job.sent, settings, state);
                state.say_again(notice.to_owned());
            }
            // `run` answers a Look with Found and the rest with Holds.
            _ => {}
        }
    }

    /// The folder holds `lib`, made from `sent`: bring in what changed here
    /// meanwhile, and keep it.
    fn agree(
        &mut self,
        lib: Library,
        sent: &Library,
        settings: &mut Settings,
        state: &mut LibraryState,
    ) {
        settings.library = library::merge(sent, &settings.library, &lib);
        state.save(settings);
        // Locus's copy first, then what was agreed. The other way round, a
        // crash between the two would make what the folder just added look
        // like something deleted here.
        if state.saved(settings)
            && let Some(dir) = &self.dir
        {
            state.keep(&synced_name(dir), &lib);
        }
        self.synced = lib;
        self.link = Link::Online;
    }

    fn away(&mut self, why: String, state: &mut LibraryState) {
        if !matches!(self.link, Link::Away(_)) {
            state.say_again(format!(
                "The library's folder can't be used: {why}. Locus uses its own copy, and your changes go to the folder when it is back"
            ));
        }
        self.link = Link::Away(why);
    }

    /// Change folder…: looks in `dir`. Nothing changes until that worked.
    pub fn choose(&mut self, dir: PathBuf, settings: &mut Settings, state: &mut LibraryState) {
        if !state.is_live() {
            state.say_again(
                "The library can't be moved now: Locus can't use its own copy".to_owned(),
            );
            return;
        }
        // Kept as text in the settings.
        if dir.to_str().is_none() {
            state.say_again("That folder's name can't be used".to_owned());
            return;
        }
        let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => a == b,
        };
        if crate::data_dir::dir().is_some_and(|own| same(&own, &dir)) {
            self.own(settings, state);
            return;
        }
        self.asking = None;
        self.begin(Purpose::Look, dir, Work::Look, settings);
    }

    /// Back to Locus's own folder, whose copy is up to date already.
    pub fn own(&mut self, settings: &mut Settings, state: &mut LibraryState) {
        if self.dir.take().is_none() {
            return;
        }
        settings.library_folder = None;
        self.job = None;
        self.asking = None;
        self.synced = Library::default();
        self.store_now = true;
        state.say_again(
            "The library is in Locus's own folder now. The file in the other folder was left there"
                .to_owned(),
        );
    }

    /// The window that asks which library to use, when there are two.
    pub fn show(&mut self, ctx: &egui::Context, settings: &Settings, state: &mut LibraryState) {
        let Some(a) = &self.asking else {
            return;
        };
        let mut open = true;
        let mut pick = None;
        crate::dialog::Dialog::new("A library is there already")
            .open(&mut open)
            .default_size([440.0, 220.0])
            .min_size([340.0, 180.0])
            .collapsible(false)
            .resizable(true)
            .show(ctx, |ui| {
                // Enter and Esc change nothing.
                let kind = crate::dialog::Confirm::Destructive;
                let esc = crate::dialog::keys(ui, kind, false).is_some();
                pick = asking_ui(ui, a, &settings.library).or(esc.then_some(Pick::Cancel));
            });
        if !open {
            pick = Some(Pick::Cancel);
        }
        if let Some(pick) = pick {
            self.answer(pick, settings, state);
        }
    }

    fn answer(&mut self, pick: Pick, settings: &Settings, state: &mut LibraryState) {
        let Some(a) = self.asking.take() else {
            return;
        };
        if pick == Pick::Cancel {
            return;
        }
        // Yours as it is now, safe from the backups' rotation.
        if !state.keep(BEFORE_FOLDER, &settings.library) {
            state.say_again(
                "Your library couldn't be backed up first, so nothing was changed".to_owned(),
            );
            return;
        }
        let (work, notice) = if pick == Pick::Combine {
            let ours = settings.library.clone();
            (
                Work::Combine { ours },
                "Both libraries are together in the chosen folder now",
            )
        } else {
            (
                Work::Use,
                "Locus uses that folder's library now. Yours from before is kept in Locus's own folder, as library.before-folder.locuslib",
            )
        };
        self.begin(Purpose::Connect(notice), a.dir, work, settings);
    }

    /// Locus is closing: gives the last change a moment to get there.
    pub fn finish(&mut self, settings: &mut Settings, state: &mut LibraryState) {
        let until = Instant::now() + EXIT_WAIT;
        // Twice: a job under way may have started before the last change.
        for _ in 0..2 {
            if self.unsent(settings, state) {
                self.refresh(settings, state);
            }
            if self.link != Link::Online {
                return;
            }
            let Some(job) = &self.job else {
                return;
            };
            let left = until.saturating_duration_since(Instant::now());
            match job.answer.recv_timeout(left) {
                Ok(a) => self.take(a, settings, state),
                Err(_) => return,
            }
        }
    }

    /// The setting changed and should be stored now, once.
    pub fn take_store_now(&mut self) -> bool {
        std::mem::take(&mut self.store_now)
    }

    /// The library file in use.
    #[must_use]
    pub fn file(&self) -> Option<PathBuf> {
        let dir = self.dir.clone().or_else(crate::data_dir::dir)?;
        Some(dir.join(FileStore::file_name(LIBRARY)))
    }

    #[must_use]
    pub fn place(&self) -> Option<Place> {
        Some(Place {
            path: self.file()?.display().to_string(),
            chosen: self.dir.as_ref().map(|_| self.link.clone()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    Combine,
    Use,
    Cancel,
}

/// "3 gradients, 1 brush".
fn contents(lib: &Library) -> String {
    let parts: Vec<String> = LibKind::ALL
        .into_iter()
        .filter(|k| k.len(lib) > 0)
        .map(|k| k.count(k.len(lib)))
        .collect();
    if parts.is_empty() {
        "nothing".to_owned()
    } else {
        parts.join(", ")
    }
}

fn asking_ui(ui: &mut egui::Ui, a: &Asking, ours: &Library) -> Option<Pick> {
    let mut pick = None;
    ui.label("The folder you chose already has a Locus library in it.");
    ui.label(format!("There: {}.", contents(&a.theirs)));
    ui.label(format!("Yours: {}.", contents(ours)));
    if let Some(n) = &a.left_out {
        ui.colored_label(ui.visuals().warn_fg_color, n);
    }
    ui.add_space(6.0);
    ui.weak("Combining keeps everything from both. Yours is backed up first either way.");
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Combine both")
            .on_hover_text("Where both have a changed copy of the same item, both copies are kept")
            .clicked()
        {
            pick = Some(Pick::Combine);
        }
        if ui
            .button("Use the one there")
            .on_hover_text("Your library is replaced by the folder's")
            .clicked()
        {
            pick = Some(Pick::Use);
        }
        if ui.button("Cancel").clicked() {
            pick = Some(Pick::Cancel);
        }
    });
    pick
}

/// Show in folder: the system's file manager, with `file` selected where it
/// can do that. The path is one argument, never part of a shell command.
///
/// # Errors
/// A message for the user when the file manager couldn't be started.
pub fn reveal(file: &Path) -> Result<(), String> {
    let mut cmd;
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        cmd = std::process::Command::new("explorer.exe");
        // Explorer reads its own command line and wants the quotes around
        // the path only. A Windows path can't hold a quote.
        cmd.raw_arg(format!("/select,\"{}\"", file.display()));
    }
    #[cfg(target_os = "macos")]
    {
        cmd = std::process::Command::new("open");
        cmd.arg("-R").arg(file);
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        cmd = std::process::Command::new("xdg-open");
        cmd.arg(file.parent().unwrap_or(file));
    }
    cmd.spawn()
        .map(drop)
        .map_err(|e| format!("The folder couldn't be shown ({}).", e.kind()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::library_store::MemStore;
    use crate::testutil::Cleared as _;
    use locus_doc::gradient::Gradient;
    use locus_export::library::LibGradient;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("locus-folder-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn g(uid: u64, name: &str, blue: u8) -> LibGradient {
        LibGradient {
            uid,
            name: name.to_owned(),
            with_type: false,
            gradient: Gradient::linear_from([0, 0, blue]),
        }
    }

    fn lib(items: &[(u64, &str, u8)]) -> Library {
        Library {
            gradients: items.iter().map(|(u, n, b)| g(*u, n, *b)).collect(),
            ..Library::default()
        }
    }

    fn names(lib: &Library) -> Vec<&str> {
        lib.gradients.iter().map(|g| g.name.as_str()).collect()
    }

    /// A computer: its settings, its data folder (in memory) and Locus.
    struct Pc {
        s: Settings,
        own: MemStore,
        state: LibraryState,
        folder: LibraryFolder,
    }

    impl Pc {
        fn new(items: &[(u64, &str, u8)]) -> Self {
            let own = MemStore::default();
            own.kept
                .borrow_mut()
                .insert(LIBRARY.into(), library::write(&lib(items)));
            let s = Settings {
                library_moved: crate::library_store::MOVED_KINDS.map(String::from).to_vec(),
                ..Settings::default()
            };
            Self::open(s, own)
        }

        fn open(mut s: Settings, own: MemStore) -> Self {
            s.library = Library::default();
            let state = LibraryState::start(Some(Box::new(own.clone())), &mut s, None);
            let mut folder = LibraryFolder::start(&s, &state, None);
            folder.settle = Duration::ZERO;
            Self {
                s,
                own,
                state,
                folder,
            }
        }

        /// Closes Locus without its exit wait, as a crash would, and starts
        /// it again without letting the folder answer.
        fn reopen(self) -> Self {
            Self::open(self.s, self.own)
        }

        /// Frames until nothing is under way.
        fn settle(&mut self) {
            for _ in 0..5000 {
                self.state.save(&mut self.s);
                self.folder.update(&mut self.s, &mut self.state);
                if self.folder.job.is_none() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            panic!("the folder never answered");
        }

        fn focus(&mut self) {
            self.state.refresh(&mut self.s);
            self.folder.refresh(&self.s, &self.state);
            self.settle();
        }

        fn choose(&mut self, dir: &Path) {
            self.folder
                .choose(dir.to_owned(), &mut self.s, &mut self.state);
            self.settle();
        }

        fn pick(&mut self, p: Pick) {
            self.folder.answer(p, &self.s, &mut self.state);
            self.settle();
        }

        fn own_copy(&self) -> Library {
            library::parse(&self.own.kept.borrow()[LIBRARY]).unwrap().0
        }

        fn remove(&mut self, name: &str) {
            self.s.library.gradients.retain(|g| g.name != name);
        }
    }

    fn file(dir: &Path) -> Library {
        let text = std::fs::read_to_string(dir.join("library.locuslib")).unwrap();
        library::parse(&text).unwrap().0
    }

    #[test]
    fn an_empty_folder_gets_the_library_and_locus_keeps_a_copy() {
        let dir = scratch("move");
        let mut pc = Pc::new(&[(1, "Sea", 1)]);
        pc.choose(&dir);
        assert_eq!(pc.s.library_folder.as_deref(), dir.to_str());
        assert!(pc.folder.take_store_now());
        assert_eq!(file(&dir), pc.s.library);
        // A change reaches the folder and Locus's own copy.
        pc.s.library.gradients.push(g(2, "Dawn", 2));
        pc.settle();
        assert_eq!(names(&file(&dir)), ["Sea", "Dawn"]);
        assert_eq!(pc.own_copy(), file(&dir));
        assert!(dir.join("library.backup-1.locuslib").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_computers_share_a_folder() {
        let dir = scratch("two");
        let mut a = Pc::new(&[(1, "Sea", 1), (2, "Dawn", 2)]);
        a.choose(&dir);
        let mut b = Pc::new(&[(1, "Sea", 1), (2, "Dawn", 2)]);
        b.choose(&dir);
        assert!(
            b.folder.asking.is_none(),
            "the same library: nothing to ask"
        );
        // One deletes, the other adds; both see both.
        a.remove("Sea");
        a.settle();
        b.s.library.gradients.push(g(3, "Dusk", 3));
        b.settle();
        a.focus();
        assert_eq!(names(&a.s.library), ["Dawn", "Dusk"]);
        assert_eq!(a.s.library, b.s.library);
        // Both change the same one: both are kept.
        a.s.library.gradients[0].gradient = Gradient::linear_from([9, 0, 0]);
        b.s.library.gradients[0].gradient = Gradient::linear_from([0, 9, 0]);
        a.settle();
        b.settle();
        a.focus();
        assert_eq!(a.s.library.gradients.len(), 3);
        assert_eq!(a.s.library, b.s.library);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ADR 0020 §4: a drive that isn't there never empties the library.
    /// Changes made meanwhile, deletions too, survive a restart and merge
    /// with the other computer's when the folder is back.
    #[test]
    fn a_missing_folder_is_waited_for() {
        let root = scratch("away");
        let (dir, gone) = (root.join("cloud"), root.join("unplugged"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut a = Pc::new(&[(1, "Sea", 1), (2, "Dawn", 2)]);
        a.choose(&dir);
        let mut b = Pc::new(&[(1, "Sea", 1), (2, "Dawn", 2)]);
        b.choose(&dir);
        let _ = a.state.take_notice();
        std::fs::rename(&dir, &gone).unwrap();

        a.focus();
        assert!(matches!(a.folder.link, Link::Away(_)));
        assert!(a.state.take_notice().unwrap().contains("its own copy"));
        a.remove("Sea");
        a.s.library.gradients.push(g(3, "Dusk", 3));
        a.settle();
        assert!(!dir.exists(), "the folder is never made");
        let mut a = a.reopen();
        assert_eq!(names(&a.s.library), ["Dawn", "Dusk"], "before any answer");
        a.settle();
        assert_eq!(names(&a.s.library), ["Dawn", "Dusk"]);
        assert!(!dir.exists());

        std::fs::rename(&gone, &dir).unwrap();
        b.s.library.gradients.push(g(4, "Noon", 4));
        b.settle();
        a.focus();
        assert!(a.state.take_notice().unwrap().contains("is back"));
        let mut got = names(&a.s.library);
        got.sort_unstable();
        assert_eq!(got, ["Dawn", "Dusk", "Noon"], "Sea stays deleted");
        assert_eq!(file(&dir), a.s.library);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_without_its_file_is_left_alone_until_chosen_again() {
        let dir = scratch("nofile");
        let mut pc = Pc::new(&[(1, "Sea", 1)]);
        pc.choose(&dir);
        std::fs::remove_file(dir.join("library.locuslib")).unwrap();
        pc.s.library.gradients.push(g(2, "Dawn", 2));
        pc.settle();
        pc.focus();
        assert!(matches!(pc.folder.link, Link::Away(_)));
        assert!(
            !dir.join("library.locuslib").exists(),
            "not downloaded yet?"
        );
        assert_eq!(names(&pc.own_copy()), ["Sea", "Dawn"]);
        pc.choose(&dir);
        assert_eq!(pc.folder.link, Link::Online);
        assert_eq!(names(&file(&dir)), ["Sea", "Dawn"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_no_library_is_never_overwritten() {
        for bad in ["not json", r#"{"locuslib": 99, "kinds": {}}"#] {
            let dir = scratch("bad");
            let path = dir.join("library.locuslib");
            std::fs::write(&path, bad).unwrap();
            let mut pc = Pc::new(&[(1, "Sea", 1)]);
            pc.choose(&dir);
            assert_eq!(pc.s.library_folder, None, "refused");
            assert!(pc.state.take_notice().unwrap().contains("can't be used"));
            // Gone bad later: Locus's copy goes on.
            std::fs::remove_file(&path).unwrap();
            pc.choose(&dir);
            std::fs::write(&path, bad).unwrap();
            pc.s.library.gradients.push(g(2, "Dawn", 2));
            pc.settle();
            pc.focus();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
            assert_eq!(names(&pc.own_copy()), ["Sea", "Dawn"]);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_library_already_there_is_asked_about() {
        let dir = scratch("ask");
        let theirs = lib(&[(5, "Theirs", 5), (1, "Sea", 9)]);
        std::fs::write(dir.join("library.locuslib"), library::write(&theirs)).unwrap();
        let ours = lib(&[(1, "Sea", 1)]);
        // Cancel changes nothing.
        let mut pc = Pc::new(&[(1, "Sea", 1)]);
        pc.choose(&dir);
        assert!(pc.folder.asking.is_some());
        pc.pick(Pick::Cancel);
        assert_eq!(pc.s.library, ours);
        assert_eq!(pc.s.library_folder, None);
        assert_eq!(file(&dir), theirs);
        // Use: theirs as it is, with ours kept.
        pc.choose(&dir);
        pc.pick(Pick::Use);
        assert_eq!(pc.s.library, theirs);
        assert_eq!(file(&dir), theirs);
        let kept = pc.own.kept.borrow()[BEFORE_FOLDER].clone();
        assert_eq!(library::parse(&kept).unwrap().0, ours);
        // Combine: nothing of either is lost.
        let mut pc = Pc::new(&[(1, "Sea", 1)]);
        pc.choose(&dir);
        pc.pick(Pick::Combine);
        let all = &pc.s.library.gradients;
        for want in theirs.gradients.iter().chain(&ours.gradients) {
            assert!(all.iter().any(|g| g.gradient == want.gradient));
        }
        assert_eq!(all.len(), 3);
        assert_eq!(file(&dir), pc.s.library);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn going_back_to_locus_s_folder_leaves_the_other_file() {
        let dir = scratch("back");
        let mut pc = Pc::new(&[(1, "Sea", 1)]);
        pc.choose(&dir);
        let there = file(&dir);
        pc.folder.own(&mut pc.s, &mut pc.state);
        assert_eq!(pc.s.library_folder, None);
        pc.s.library.gradients.push(g(2, "Dawn", 2));
        pc.settle();
        assert_eq!(file(&dir), there);
        assert_eq!(names(&pc.own_copy()), ["Sea", "Dawn"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Locus's copy was deleted: what the settings still had from before the
    /// library is not brought back into the folder.
    #[test]
    fn a_lost_copy_is_filled_from_the_folder() {
        let dir = scratch("lost");
        let mut pc = Pc::new(&[(1, "Sea", 1)]);
        pc.choose(&dir);
        let want = file(&dir);
        pc.own.kept.borrow_mut().remove(LIBRARY);
        pc.s.gradient_presets = vec![crate::settings::GradientPreset {
            name: "Long gone".into(),
            gradient: Gradient::linear_from([7, 7, 7]),
            with_type: false,
        }];
        let mut pc = pc.reopen();
        pc.settle();
        assert_eq!(pc.s.library, want);
        assert_eq!(file(&dir), want);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When Locus's copy can't be written, what was agreed isn't recorded
    /// either: else the folder's new items would count as deleted here.
    #[test]
    fn what_was_agreed_is_kept_only_after_the_copy() {
        let dir = scratch("order");
        let mut a = Pc::new(&[(1, "Sea", 1)]);
        a.choose(&dir);
        let mut b = Pc::new(&[(1, "Sea", 1)]);
        b.choose(&dir);
        b.s.library.gradients.push(g(2, "Dawn", 2));
        b.settle();
        *a.own.refuse.borrow_mut() = Some("the disk is full".into());
        *a.own.refuse_only.borrow_mut() = Some(LIBRARY.into());
        a.focus();
        assert_eq!(names(&a.s.library), ["Sea", "Dawn"]);
        *a.own.refuse.borrow_mut() = None;
        let mut a = a.reopen();
        a.settle();
        assert_eq!(names(&a.s.library), ["Sea", "Dawn"]);
        assert_eq!(names(&file(&dir)), ["Sea", "Dawn"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_sends_the_last_change() {
        let dir = scratch("exit");
        let mut pc = Pc::new(&[(1, "Sea", 1)]);
        pc.choose(&dir);
        pc.folder.settle = Duration::from_secs(60);
        pc.s.library.gradients.push(g(2, "Dawn", 2));
        pc.state.save(&mut pc.s);
        pc.folder.update(&mut pc.s, &mut pc.state);
        assert_eq!(names(&file(&dir)), ["Sea"], "still settling");
        pc.folder.finish(&mut pc.s, &mut pc.state);
        assert_eq!(names(&file(&dir)), ["Sea", "Dawn"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_kept_name_stays_the_same_between_versions() {
        assert_eq!(synced_name(Path::new("a")), "synced-af63dc4c8601ec8c");
        assert_ne!(synced_name(Path::new("a")), synced_name(Path::new("b")));
    }

    #[test]
    fn the_question_draws() {
        let a = Asking {
            dir: PathBuf::new(),
            theirs: lib(&[(1, "Sea", 1), (2, "Dawn", 2)]),
            left_out: None,
        };
        let ctx = egui::Context::default();
        let out = ctx
            .run_ui(egui::RawInput::default(), |ui| {
                assert_eq!(asking_ui(ui, &a, &Library::default()), None);
            })
            .cleared();
        let said: String = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(said.contains("There: 2 gradients."), "{said}");
        assert!(said.contains("Yours: nothing."), "{said}");
    }
}
