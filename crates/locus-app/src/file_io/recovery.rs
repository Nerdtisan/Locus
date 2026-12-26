// SPDX-License-Identifier: AGPL-3.0-or-later

//! The desktop recovery copy of unsaved work (#928): written beside the
//! settings while the drawing has changes, and offered back after Locus
//! closed without saving or discarding them.
//!
//! Each running Locus has its own `<id>.locus`, with `<id>.json` saying which
//! drawing it is of, and holds a lock on `<id>.lock` for as long as it runs.
//! A copy whose lock can be taken was left by a Locus that died, so two
//! windows never touch each other's. All writing and removing happens on one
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
use serde::{Deserialize, Serialize};

/// Starts a Locus to open one copy: `--recover <copy>`.
pub const FLAG: &str = "--recover";
/// The folder, in the data folder.
pub const FOLDER: &str = "recovery";
/// Write once the drawing has been left alone this long, seconds.
const QUIET: f64 = 5.0;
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
}

impl Store {
    fn file(&self, ext: &str) -> PathBuf {
        self.folder.join(format!("{}.{ext}", self.id))
    }

    /// Answers with the size of the copy.
    fn write(&mut self, doc: &Document, about: &About) -> Result<usize, String> {
        let io = |e: std::io::Error| format!("{}", e.kind());
        if self.lock.is_none() {
            std::fs::create_dir_all(&self.folder).map_err(io)?;
            let lock = open_lock(&self.file("lock")).map_err(io)?;
            lock.try_lock()
                .map_err(|_| "the copy is in use".to_owned())?;
            self.lock = Some(lock);
        }
        let text = locus_doc::file::save(doc).map_err(|e| e.to_string())?;
        if text.len() > locus_doc::file::MAX_FILE_BYTES {
            return Err("the drawing is too large".to_owned());
        }
        let about = serde_json::to_string(about).map_err(|e| e.to_string())?;
        // The old copy stays whole until the new one has taken its place.
        super::write_atomic(&self.file("json"), about.as_bytes())?;
        super::write_atomic(&self.file("locus"), text.as_bytes())?;
        self.drop_retired();
        Ok(text.len())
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
    for ext in ["locus", "json", "lock"] {
        let _ = std::fs::remove_file(copy.with_extension(ext));
    }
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
        };
        let worker = std::thread::Builder::new()
            .name("recovery".to_owned())
            .spawn(move || {
                for ask in asked {
                    match ask {
                        Ask::Write(doc, about) => {
                            let _ = answer.send(store.write(&doc, &about));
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
