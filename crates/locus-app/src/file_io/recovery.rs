// SPDX-License-Identifier: AGPL-3.0-or-later

//! The desktop recovery copy of unsaved work (#928): written beside the
//! settings while the drawing has changes, and offered back after Locus
//! closed without saving or discarding them.
//!
//! Each running Locus has its own `<id>.locus`, with `<id>.json` saying which
//! drawing it is of, and holds a lock on `<id>.lock` for as long as it runs.
//! A copy whose lock can be taken was left by a Locus that died, so two
//! windows never touch each other's.
//!
//! Pictures are written once each, as `<id>-<n>.pic`, and the copy names
//! them (#935): only the drawing itself is rewritten after a change. New
//! pictures go to disk first, then the copy, then those it no longer names
//! are removed, so a stop between any two leaves a copy that opens. All writing and removing happens on one
//! worker thread, in the order asked: a large drawing costs the UI only the
//! clone, and a removal can't be overtaken by an earlier write.
//!
//! Nothing here is logged, and nothing leaves the computer (§16.4).

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use locus_doc::Document;
use locus_doc::stored::Stored;
use serde::{Deserialize, Serialize};

/// Starts a Locus to open one copy: `--recover <copy>`.
pub const FLAG: &str = "--recover";
/// The folder, in the data folder.
pub const FOLDER: &str = "recovery";
/// Write once the drawing has been left alone this long, seconds.
pub(super) const QUIET: f64 = 5.0;
/// And at least this often while changes keep coming, seconds.
const AT_LEAST: f64 = 30.0;
/// A large copy is written less often, so that copies stay under about this
/// much an hour: a 40 MB one every two and a half minutes or so.
const BYTES_AN_HOUR: f64 = 1.0e9;
/// After a failed write, try again this much later, seconds.
const RETRY: f64 = 10.0;
/// Largest side file read.
const INFO_CAP: u64 = 64 * 1024;

/// What a copy is of.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct About {
    /// The drawing's file name, if it had one.
    pub name: Option<String>,
    /// The file it was opened from or saved to, if any.
    pub path: Option<PathBuf>,
    /// When the copy was written, seconds after 1970.
    pub written: u64,
}

/// A copy left by a Locus that is no longer running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    /// The copy itself.
    pub copy: PathBuf,
    pub about: About,
    /// The drawing's own file has changed since the copy was written.
    pub file_is_newer: bool,
}

#[derive(Debug)]
enum Ask {
    Write(Box<Document>, About),
    /// Delete this Locus's own copy.
    Remove,
    /// Delete a left-over copy once our next write is safely on disk. Its
    /// lock is held until then, so no other Locus offers or deletes it.
    Retire(PathBuf, File),
}

/// The worker's side: this Locus's files.
struct Store {
    folder: PathBuf,
    id: String,
    lock: Option<File>,
    retire: Vec<(PathBuf, File)>,
    /// What is on disk beside the copy, by number. Holding the data keeps
    /// its address from passing to another picture.
    pictures: Vec<(Stored, u64)>,
    next: u64,
    #[cfg(test)]
    stop: Option<Stop>,
}

/// Where a test ends a write, as a killed Locus would.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    AfterPictures,
    AfterCopy,
}

impl Store {
    fn file(&self, ext: &str) -> PathBuf {
        self.folder.join(format!("{}.{ext}", self.id))
    }

    /// Answers with the size of the copy.
    fn write(&mut self, doc: Document, about: &About) -> Result<usize, String> {
        let io = |e: std::io::Error| format!("{}", e.kind());
        if self.lock.is_none() {
            std::fs::create_dir_all(&self.folder).map_err(io)?;
            let lock = open_lock(&self.file("lock")).map_err(io)?;
            lock.try_lock()
                .map_err(|_| "the copy is in use".to_owned())?;
            self.lock = Some(lock);
        }
        let mut used = Vec::new();
        let mut added = 0;
        let text = locus_doc::file::save_stored(doc, &mut |what| {
            let (n, wrote) = self.keep(what)?;
            used.push(n);
            added += wrote;
            Ok(format!("{}-{n}.pic", self.id))
        })
        .map_err(|e| e.to_string())?;
        #[cfg(test)]
        if self.stop == Some(Stop::AfterPictures) {
            return Ok(added);
        }
        if text.len() > locus_doc::file::MAX_FILE_BYTES {
            return Err("the drawing is too large".to_owned());
        }
        let about = serde_json::to_string(about).map_err(|e| e.to_string())?;
        // The old copy stays whole until the new one has taken its place.
        super::write_atomic(&self.file("json"), about.as_bytes())?;
        super::write_atomic(&self.file("locus"), text.as_bytes())?;
        #[cfg(test)]
        if self.stop == Some(Stop::AfterCopy) {
            return Ok(text.len() + added);
        }
        let gone: Vec<u64> = self
            .pictures
            .iter()
            .map(|(_, n)| *n)
            .filter(|n| !used.contains(n))
            .collect();
        for n in &gone {
            let _ = std::fs::remove_file(self.picture(*n));
        }
        self.pictures.retain(|(_, n)| !gone.contains(n));
        self.drop_retired();
        Ok(text.len() + added)
    }

    fn picture(&self, n: u64) -> PathBuf {
        self.folder.join(format!("{}-{n}.pic", self.id))
    }

    /// The number `what` is kept under, and the bytes written to have it
    /// there: none where it already is.
    fn keep(&mut self, what: Stored) -> Result<(u64, usize), String> {
        let len = what.bytes().len();
        if let Some(n) = self
            .pictures
            .iter()
            .find(|(kept, _)| kept.is(&what))
            .map(|(_, n)| *n)
        {
            if std::fs::metadata(self.picture(n)).is_ok_and(|m| m.len() == len as u64) {
                return Ok((n, 0));
            }
            self.pictures.retain(|(_, at)| *at != n);
        }
        self.next += 1;
        super::write_atomic(&self.picture(self.next), what.bytes())?;
        self.pictures.push((what, self.next));
        Ok((self.next, len))
    }

    fn drop_retired(&mut self) {
        for (old, lock) in self.retire.drain(..) {
            drop(lock);
            discard(&old);
        }
    }

    /// The work is saved or discarded, so a copy it was opened from goes
    /// too, written over or not.
    fn remove(&mut self) {
        self.drop_retired();
        discard(&self.file("locus"));
        self.pictures.clear();
        self.lock = None;
        let _ = std::fs::remove_file(self.file("lock"));
    }
}

fn open_lock(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// Take a left-over copy, so that no other Locus touches it while the lock is
/// held. `None` where another has it.
#[must_use]
pub fn claim(copy: &Path) -> Option<File> {
    let lock = open_lock(&copy.with_extension("lock")).ok()?;
    lock.try_lock().ok()?;
    Some(lock)
}

/// Delete a copy and what goes with it.
pub fn discard(copy: &Path) {
    if let (Some(folder), Some(stem)) = (copy.parent(), copy.file_stem().and_then(|s| s.to_str()))
        && let Ok(entries) = std::fs::read_dir(folder)
    {
        for e in entries.filter_map(Result::ok) {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            // Its pictures, and any half-written file of a Locus that died.
            let half = name.starts_with('.')
                && name.ends_with(".tmp")
                && (name[1..].starts_with(&format!("{stem}."))
                    || name[1..].starts_with(&format!("{stem}-")));
            if half || is_picture_of(stem, name) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    for ext in ["locus", "json", "lock"] {
        let _ = std::fs::remove_file(copy.with_extension(ext));
    }
}

/// Whether `name` is `<stem>-<digits>.pic`.
fn is_picture_of(stem: &str, name: &str) -> bool {
    name.strip_prefix(stem)
        .and_then(|r| r.strip_prefix('-'))
        .and_then(|r| r.strip_suffix(".pic"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A picture `copy` names, read from beside it. Any name but one of its own
/// is never opened, and nor is a link or an oversized file.
#[must_use]
pub fn picture(copy: &Path, name: &str) -> Option<Vec<u8>> {
    let stem = copy.file_stem()?.to_str()?;
    if !is_picture_of(stem, name) {
        return None;
    }
    let path = copy.with_file_name(name);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    (meta.is_file() && meta.len() <= locus_doc::image::MAX_IMAGE_BYTES as u64)
        .then(|| std::fs::read(&path).ok())
        .flatten()
}

/// The copies in `folder` that no running Locus holds, newest first.
#[must_use]
pub fn leftovers(folder: &Path) -> Vec<Leftover> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut found: Vec<Leftover> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "locus"))
        // Taken and let go at once: a running Locus holds its own.
        .filter(|p| claim(p).is_some())
        .map(leftover)
        .collect();
    found.sort_by_key(|l| std::cmp::Reverse(l.about.written));
    found
}

/// What is known of one copy.
#[must_use]
pub fn leftover(copy: PathBuf) -> Leftover {
    let about = read_about(&copy);
    let file_is_newer = about
        .path
        .as_deref()
        .and_then(modified)
        .is_some_and(|at| at > about.written);
    Leftover {
        copy,
        about,
        file_is_newer,
    }
}

/// The side file, or what the copy itself tells where that is missing or
/// damaged: its time.
fn read_about(copy: &Path) -> About {
    let side = copy.with_extension("json");
    std::fs::metadata(&side)
        .ok()
        .filter(|m| m.len() <= INFO_CAP)
        .and_then(|_| std::fs::read_to_string(&side).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| About {
            written: modified(copy).unwrap_or(0),
            ..About::default()
        })
}

fn modified(path: &Path) -> Option<u64> {
    let at = std::fs::metadata(path).ok()?.modified().ok()?;
    at.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// Seconds after 1970, now.
#[must_use]
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// How long ago `written` was, in words: finer than one unit up to two days,
/// as people remember when they were working. No clock time: the computer's
/// time zone isn't known without another dependency.
#[must_use]
pub fn ago(written: u64, now: u64) -> String {
    let s = now.saturating_sub(written);
    let count = |n: u64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    let two = |big: String, n: u64, unit: &str| match n {
        0 => format!("{big} ago"),
        _ => format!("{big} {} ago", count(n, unit)),
    };
    match s {
        0..60 => "less than a minute ago".to_owned(),
        60..3_600 => format!("{} ago", count(s / 60, "minute")),
        3_600..86_400 => two(count(s / 3_600, "hour"), s % 3_600 / 60, "minute"),
        86_400..172_800 => two(count(1, "day"), s % 86_400 / 3_600, "hour"),
        _ => format!("{} ago", count(s / 86_400, "day")),
    }
}

/// Decides when to write, and hands the work to the worker.
#[derive(Debug)]
pub struct Recorder {
    ask: Option<Sender<Ask>>,
    done: Receiver<Result<usize, String>>,
    worker: Option<JoinHandle<()>>,
    /// What the drawing was last seen as: it changes with every edit.
    seen: Option<(u64, u64)>,
    /// When the changes not yet copied began, and when the last one came.
    changed: Option<(f64, f64)>,
    writing: bool,
    /// The last copy's size, and when its write was started.
    size: usize,
    started: Option<f64>,
    retry_at: f64,
    /// A failure has been said; not again until a write works.
    failed: bool,
}

impl Recorder {
    /// Keeps this Locus's copy in `folder`. `woken` is called when a write
    /// has ended. `None` where no thread can be started.
    #[must_use]
    pub fn start(folder: PathBuf, woken: impl Fn() + Send + 'static) -> Option<Self> {
        static STARTED: AtomicU32 = AtomicU32::new(0);
        let id = format!(
            "{}-{}-{}",
            unix_now(),
            std::process::id(),
            STARTED.fetch_add(1, Ordering::Relaxed)
        );
        let (ask, asked) = channel::<Ask>();
        let (answer, done) = channel();
        let mut store = Store {
            folder,
            id,
            lock: None,
            retire: Vec::new(),
            pictures: Vec::new(),
            next: 0,
            #[cfg(test)]
            stop: None,
        };
        let worker = std::thread::Builder::new()
            .name("recovery".to_owned())
            .spawn(move || {
                for ask in asked {
                    match ask {
                        Ask::Write(doc, about) => {
                            let _ = answer.send(store.write(*doc, &about));
                            woken();
                        }
                        Ask::Remove => store.remove(),
                        Ask::Retire(old, lock) => store.retire.push((old, lock)),
                    }
                }
            })
            .ok()?;
        Some(Self {
            ask: Some(ask),
            done,
            worker: Some(worker),
            seen: None,
            changed: None,
            writing: false,
            size: 0,
            started: None,
            retry_at: 0.0,
            failed: false,
        })
    }

    fn send(&self, ask: Ask) {
        if let Some(s) = &self.ask {
            // A dead worker means no copy; the drawing is unaffected.
            let _ = s.send(ask);
        }
    }

    /// The drawing is as it is saved, or its changes were discarded.
    pub fn clean(&mut self) {
        self.changed = None;
        self.send(Ask::Remove);
    }

    /// `copy` has been opened: delete it once ours holds the work.
    pub fn retire(&mut self, copy: PathBuf, lock: File) {
        // What was opened is a change to copy, even where no frame has been
        // seen before it.
        self.seen = Some((u64::MAX, u64::MAX));
        self.send(Ask::Retire(copy, lock));
    }

    /// Call every frame. `holding` is a pointer button down: no copy starts
    /// in the middle of a drag. `dirty` and `copy` are only asked when a
    /// write is due. Returns how soon to be called again, and a message the
    /// first time a write fails.
    pub fn tick(
        &mut self,
        now: f64,
        seen: (u64, u64),
        holding: bool,
        dirty: impl FnOnce() -> bool,
        copy: impl FnOnce() -> (Document, About),
    ) -> (Option<f64>, Option<String>) {
        let mut said = None;
        while let Ok(result) = self.done.try_recv() {
            self.writing = false;
            match result {
                Ok(size) => {
                    self.size = size;
                    self.failed = false;
                }
                Err(why) => {
                    // Nothing was written, so nothing to space out from.
                    self.started = None;
                    self.retry_at = now + RETRY;
                    self.changed.get_or_insert((now - AT_LEAST, now - QUIET));
                    if !std::mem::replace(&mut self.failed, true) {
                        said = Some(format!(
                            "The recovery copy of your unsaved work could not be written ({why}). \
                             Save your drawing."
                        ));
                    }
                }
            }
        }
        match self.seen.replace(seen) {
            Some(was) if was != seen => {
                let first = self.changed.map_or(now, |(first, _)| first);
                self.changed = Some((first, now));
            }
            _ => {}
        }
        let Some((first, last)) = self.changed else {
            return (None, said);
        };
        if self.writing {
            return (None, said);
        }
        let spaced = self
            .started
            .map_or(0.0, |at| at + self.size as f64 * 3600.0 / BYTES_AN_HOUR);
        let due = (last + QUIET)
            .min(first + AT_LEAST)
            .max(self.retry_at)
            .max(spaced);
        if now < due || holding {
            return (Some((due - now).max(0.5)), said);
        }
        self.changed = None;
        if dirty() {
            let (doc, about) = copy();
            self.writing = true;
            self.started = Some(now);
            self.send(Ask::Write(Box::new(doc), about));
        } else {
            self.send(Ask::Remove);
        }
        (None, said)
    }

    /// Stop. `keep` leaves the copy for next time, where work is unsaved and
    /// nobody chose to discard it.
    pub fn finish(mut self, keep: bool) {
        if !keep {
            self.send(Ask::Remove);
        }
        self.ask = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use locus_doc::{Command, Editor, ImageFormat, ImagePlacement, LayerId, Operation, RefImage};
    use locus_geom::Vec2;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locus-rec-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn about(name: &str) -> About {
        About {
            name: Some(name.to_owned()),
            path: None,
            written: unix_now(),
        }
    }

    /// Change, leave it alone, and wait for the write to end.
    fn write(r: &mut Recorder, at: f64, stamp: u64, name: &str) {
        let copy = || (crate::demo::sketch(), about(name));
        r.tick(at, (0, stamp - 1), false, || true, copy);
        r.tick(at, (0, stamp), false, || true, copy);
        r.tick(at + QUIET, (0, stamp), false, || true, copy);
        r.done.recv().unwrap().unwrap();
        r.writing = false;
    }

    fn copies(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |d| {
            d.filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|x| x == "locus"))
                .count()
        })
    }

    /// Nothing until the drawing has been left alone; not during a drag; and
    /// at the latest after [`AT_LEAST`] while changes keep coming.
    #[test]
    fn it_waits_for_quiet_but_not_for_ever() {
        let dir = scratch("when");
        let mut r = Recorder::start(dir.clone(), || {}).unwrap();
        let asked = std::cell::Cell::new(0);
        let tick = |r: &mut Recorder, now: f64, stamp: u64, holding: bool| {
            r.tick(
                now,
                (0, stamp),
                holding,
                || true,
                || {
                    asked.set(asked.get() + 1);
                    (crate::demo::sketch(), about("a"))
                },
            )
        };
        tick(&mut r, 0.0, 1, false);
        tick(&mut r, 100.0, 1, false);
        assert_eq!(asked.get(), 0, "nothing changed");
        tick(&mut r, 101.0, 2, false);
        tick(&mut r, 105.0, 2, false);
        assert_eq!(asked.get(), 0, "not quiet long enough");
        tick(&mut r, 107.0, 2, true);
        assert_eq!(asked.get(), 0, "a button is down");
        tick(&mut r, 108.0, 2, false);
        assert_eq!(asked.get(), 1);
        r.done.recv().unwrap().unwrap();
        r.writing = false;
        // A change every second: still written once half a minute has gone.
        for k in 0..40 {
            tick(
                &mut r,
                200.0 + f64::from(k),
                10 + u64::from(k as u32),
                false,
            );
        }
        assert_eq!(asked.get(), 2);
        r.finish(false);
        assert_eq!(copies(&dir), 0);
    }

    /// A copy survives a Locus that ends without saying goodbye, and is not
    /// offered while that Locus runs.
    #[test]
    fn a_dead_locuss_copy_is_left_over_and_a_live_ones_is_not() {
        let dir = scratch("left");
        let mut a = Recorder::start(dir.clone(), || {}).unwrap();
        let mut b = Recorder::start(dir.clone(), || {}).unwrap();
        write(&mut a, 0.0, 2, "first");
        write(&mut b, 0.0, 2, "second");
        assert_eq!(copies(&dir), 2);
        assert!(leftovers(&dir).is_empty(), "both are running");
        // As a killed process: the lock goes, the files stay.
        a.finish(true);
        let left = leftovers(&dir);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].about.name.as_deref(), Some("first"));
        assert!(crate::file_io::read_document(&left[0].copy).is_ok());
        // A half-written new copy beside it changes nothing.
        std::fs::write(dir.join(".x.locus.1.tmp"), b"half").unwrap();
        assert_eq!(leftovers(&dir).len(), 1);
        b.finish(false);
        assert_eq!(copies(&dir), 1, "only its own is removed");
    }

    /// A damaged copy or side file is listed and kept, never deleted.
    #[test]
    fn a_damaged_copy_is_kept() {
        let dir = scratch("damaged");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("1.locus"), b"not a drawing").unwrap();
        std::fs::write(dir.join("1.json"), b"not json").unwrap();
        let left = leftovers(&dir);
        assert_eq!(left.len(), 1);
        assert!(left[0].about.written > 0 && left[0].about.name.is_none());
        assert!(crate::file_io::read_document(&left[0].copy).is_err());
        assert!(left[0].copy.exists());
        discard(&left[0].copy);
        assert!(leftovers(&dir).is_empty());
    }

    /// The drawing's own file, saved since, is pointed out.
    #[test]
    fn a_newer_file_is_said() {
        let dir = scratch("newer");
        std::fs::create_dir_all(&dir).unwrap();
        let own = dir.join("own.txt");
        std::fs::write(&own, b"x").unwrap();
        for (id, written, newer) in [("1", 1, true), ("2", unix_now() + 3600, false)] {
            let about = About {
                name: None,
                path: Some(own.clone()),
                written,
            };
            std::fs::write(dir.join(format!("{id}.locus")), b"x").unwrap();
            std::fs::write(
                dir.join(format!("{id}.json")),
                serde_json::to_string(&about).unwrap(),
            )
            .unwrap();
            let found = leftovers(&dir);
            let one = found.iter().find(|l| l.about.written == written).unwrap();
            assert_eq!(one.file_is_newer, newer);
        }
    }

    /// An opened copy goes only once the new one is on disk.
    #[test]
    fn an_opened_copy_goes_after_the_next_write() {
        let dir = scratch("retire");
        let mut a = Recorder::start(dir.clone(), || {}).unwrap();
        write(&mut a, 0.0, 2, "old");
        a.finish(true);
        let old = leftovers(&dir).remove(0).copy;
        let mut b = Recorder::start(dir.clone(), || {}).unwrap();
        b.retire(old.clone(), claim(&old).unwrap());
        write(&mut b, 0.0, 2, "new");
        assert!(!old.exists());
        assert_eq!(copies(&dir), 1);
        b.finish(true);
        // Saved before our own copy was written: it still goes.
        let old = leftovers(&dir).remove(0).copy;
        let mut c = Recorder::start(dir.clone(), || {}).unwrap();
        c.retire(old.clone(), claim(&old).unwrap());
        c.clean();
        c.finish(true);
        assert!(!old.exists());
        assert_eq!(copies(&dir), 0);
    }

    /// A large copy is written less often; a small one as usual.
    #[test]
    fn large_copies_are_spaced_out() {
        let dir = scratch("large");
        let mut r = Recorder::start(dir.clone(), || {}).unwrap();
        let tick = |r: &mut Recorder, now: f64, stamp: u64| {
            r.tick(
                now,
                (0, stamp),
                false,
                || true,
                || (crate::demo::sketch(), about("a")),
            );
            r.writing
        };
        tick(&mut r, 0.0, 1);
        tick(&mut r, 1.0, 2);
        assert!(tick(&mut r, 6.0, 2));
        r.done.recv().unwrap().unwrap();
        r.writing = false;
        // As a drawing with a 30 MB picture: 40 MB is 144 s of the hour's GB.
        r.size = 40_000_000;
        tick(&mut r, 7.0, 3);
        assert!(!tick(&mut r, 12.0, 3), "quiet, but too soon");
        assert!(!tick(&mut r, 149.0, 3));
        assert!(tick(&mut r, 150.0, 3));
        r.finish(false);
    }

    #[test]
    fn a_failed_write_is_said_once_and_tried_again() {
        let dir = scratch("full");
        // A file where the folder should be: every write fails.
        std::fs::write(&dir, b"").unwrap();
        let mut r = Recorder::start(dir.clone(), || {}).unwrap();
        let tick = |r: &mut Recorder, now: f64, stamp: u64| {
            r.tick(
                now,
                (0, stamp),
                false,
                || true,
                || (crate::demo::sketch(), about("a")),
            )
        };
        tick(&mut r, 0.0, 1);
        tick(&mut r, 1.0, 2);
        tick(&mut r, 6.0, 2);
        let wait_for = |r: &mut Recorder, now: f64| loop {
            let (again, said) = tick(r, now, 2);
            if !r.writing {
                break (again, said);
            }
            std::thread::yield_now();
        };
        let (again, said) = wait_for(&mut r, 7.0);
        assert!(said.unwrap().contains("could not be written"));
        assert_eq!(again, Some(RETRY));
        tick(&mut r, 7.0 + RETRY, 2);
        assert!(r.writing, "tried again");
        assert_eq!(wait_for(&mut r, 30.0).1, None, "not said twice");
        r.finish(false);
        std::fs::remove_file(&dir).unwrap();
    }

    fn png(fill: u8) -> RefImage {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.resize(5_000, fill);
        RefImage {
            format: ImageFormat::Png,
            width_px: 4,
            height_px: 2,
            data: data.into(),
            placement: ImagePlacement {
                origin: Vec2::ZERO,
                mm_per_px: 0.5,
                opacity: 0.5,
                rotation: 0.0,
                mm_per_px_y: None,
            },
            svg: None,
        }
    }

    /// A drawing with one picture for each of `pictures`.
    fn with_pictures(pictures: &[RefImage]) -> Document {
        let mut ed = Editor::new(Document::new());
        for image in pictures {
            let layer = LayerId::new(ed.document().next_id());
            ed.apply(&Command::Compound {
                label: "Import".to_owned(),
                commands: vec![
                    Command::AddLayer {
                        name: "p.png".to_owned(),
                        colour: [0, 0, 0],
                        operation: Operation::Reference,
                    },
                    Command::AddImage {
                        layer,
                        image: Box::new(image.clone()),
                    },
                ],
            })
            .unwrap();
        }
        ed.into_document()
    }

    fn store(tag: &str) -> Store {
        Store {
            folder: scratch(tag),
            id: "1-2-0".to_owned(),
            lock: None,
            retire: Vec::new(),
            pictures: Vec::new(),
            next: 0,
            stop: None,
        }
    }

    fn files(dir: &Path, ext: &str) -> Vec<String> {
        let mut found: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(ext))
            .collect();
        found.sort();
        found
    }

    fn recovered(s: &Store) -> (String, usize) {
        let read = crate::file_io::read_copy(&s.file("locus")).unwrap();
        let (doc, missing) = (read.loaded.document, read.missing);
        (locus_doc::file::save(&doc).unwrap(), missing.pictures)
    }

    fn text(doc: &Document) -> String {
        locus_doc::file::save(doc).unwrap()
    }

    /// #935: a picture is written once, however often the copy is; the copy
    /// stays small; and it reads back byte for byte.
    #[test]
    fn a_picture_is_written_once() {
        let mut s = store("once");
        let doc = with_pictures(&[png(1)]);
        let first = s.write(doc.clone(), &about("a")).unwrap();
        let second = s.write(doc.clone(), &about("a")).unwrap();
        assert!(first > 5_000 && second < 5_000, "{first} {second}");
        assert_eq!(files(&s.folder, ".pic"), ["1-2-0-1.pic"]);
        assert_eq!(recovered(&s), (text(&doc), 0));
        s.remove();
        assert!(files(&s.folder, "").is_empty());
    }

    /// A picture no longer named goes; undone, it comes back.
    #[test]
    fn a_dropped_picture_goes_and_undo_writes_it_again() {
        let mut s = store("undo");
        let both = with_pictures(&[png(1), png(2)]);
        s.write(both.clone(), &about("a")).unwrap();
        let one = with_pictures(&[png(1)]);
        s.write(one.clone(), &about("a")).unwrap();
        assert_eq!(files(&s.folder, ".pic").len(), 1);
        assert_eq!(recovered(&s), (text(&one), 0));
        s.write(both.clone(), &about("a")).unwrap();
        assert_eq!(recovered(&s), (text(&both), 0));
        s.remove();
    }

    /// The writer holds what it wrote, so another picture of the same size
    /// can't take its address and pass for it.
    #[test]
    fn a_new_picture_is_never_taken_for_an_old_one() {
        let mut s = store("same");
        for fill in 0..20 {
            let doc = with_pictures(&[png(fill)]);
            s.write(doc, &about("a")).unwrap();
            // The drawing is gone; only the writer still has the data.
            assert!(matches!(
                &s.pictures[..],
                [(Stored::Picture(p), _)] if std::sync::Arc::strong_count(p) == 1
            ));
            assert_eq!(recovered(&s), (text(&with_pictures(&[png(fill)])), 0));
        }
        s.remove();
    }

    /// A Locus killed between any two steps leaves a copy that opens, and
    /// retiring it takes the left-overs too.
    #[test]
    fn a_stop_between_two_steps_leaves_a_whole_copy() {
        for (stop, tag) in [(Stop::AfterPictures, "stop1"), (Stop::AfterCopy, "stop2")] {
            let mut s = store(tag);
            let old = with_pictures(&[png(1)]);
            s.write(old.clone(), &about("a")).unwrap();
            let new = with_pictures(&[png(2)]);
            s.stop = Some(stop);
            s.write(new.clone(), &about("a")).unwrap();
            // Half of another file, as a kill in the middle of one leaves.
            std::fs::write(s.folder.join(".1-2-0-3.pic.9.tmp"), b"half").unwrap();
            std::fs::write(s.folder.join(".1-2-0.locus.9.tmp"), b"half").unwrap();
            assert_eq!(files(&s.folder, ".pic").len(), 2);
            let want = if stop == Stop::AfterCopy { &new } else { &old };
            assert_eq!(recovered(&s), (text(want), 0), "{stop:?}");
            s.lock = None;
            discard(&s.file("locus"));
            assert!(
                files(&s.folder, "").is_empty(),
                "{:?}",
                files(&s.folder, "")
            );
        }
    }

    /// A lost picture leaves the rest, and nothing is deleted.
    #[test]
    fn a_cut_off_picture_costs_only_itself() {
        let mut s = store("cut");
        s.write(with_pictures(&[png(1), png(2)]), &about("a"))
            .unwrap();
        let first = s.folder.join(&files(&s.folder, ".pic")[0]);
        std::fs::write(&first, b"\x89PNG\r\n\x1a\n").unwrap();
        assert_eq!(recovered(&s).1, 1);
        assert!(first.exists() && s.file("locus").exists());
        s.remove();
    }

    /// Only a copy's own pictures are ever opened.
    #[test]
    fn no_other_name_is_opened() {
        let dir = scratch("names");
        std::fs::create_dir_all(dir.join("in")).unwrap();
        let copy = dir.join("in").join("1-2-0.locus");
        for at in [
            "secret",
            "in/secret",
            "in/1-2-1-1.pic",
            "1-2-0-1.pic",
            "in/1-2-0-1.pic",
        ] {
            std::fs::write(dir.join(at), b"x").unwrap();
        }
        assert_eq!(picture(&copy, "1-2-0-1.pic"), Some(b"x".to_vec()));
        for name in [
            "secret",
            "../secret",
            "1-2-1-1.pic",
            "../1-2-0-1.pic",
            "1-2-0-../secret.pic",
            "1-2-0-.pic",
        ] {
            assert_eq!(picture(&copy, name), None, "{name}");
        }
    }

    #[test]
    fn times_ago_read_plainly() {
        assert_eq!(ago(100, 130), "less than a minute ago");
        assert_eq!(ago(0, 60), "1 minute ago");
        assert_eq!(ago(0, 180), "3 minutes ago");
        assert_eq!(ago(0, 7_200), "2 hours ago");
        assert_eq!(ago(0, 7_800), "2 hours 10 minutes ago");
        assert_eq!(ago(0, 3_660), "1 hour 1 minute ago");
        assert_eq!(ago(0, 86_400), "1 day ago");
        assert_eq!(ago(0, 100_800), "1 day 4 hours ago");
        assert_eq!(ago(0, 3 * 86_400 + 3_600), "3 days ago");
    }
}
