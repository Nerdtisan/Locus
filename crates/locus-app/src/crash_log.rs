// SPDX-License-Identifier: AGPL-3.0-or-later

//! A small crash log (#724): the desktop exe has no console, so a panic's
//! message used to vanish. On a panic the hook writes **where** it happened
//! to `crash.log` in the data folder (so `LOCUS_DATA_DIR` moves it too).
//! Each crash also says when (UTC), on which system and which build (#925).
//!
//! What goes in is chosen so nothing of the user's can (SPEC §16.4, CLAUDE.md
//! logging rules): the app version, the panic's source location (file:line:
//! column of Locus's own code, with any build-machine folder dropped), the
//! message **only** when it is a static string (a formatted one can hold a
//! document's text, a file name or a path), and the function names of the
//! backtrace. The file keeps the last few crashes under a size cap, is
//! written locally and never sent anywhere, and writing it never panics:
//! every step ignores its own errors.
//!
//! A lost graphics device (#925) shows up as a panic far from its cause, so
//! [`watch_gpu`] also writes what wgpu says at the time, and each crash names
//! the graphics adapter. Those words are the graphics library's, not the
//! user's: they are kept, with anything shaped like a path taken out.
//! The Windows error code behind a lost device is only reported through
//! `log`, so [`keep_backend_errors`] holds the last few of those, from the
//! graphics library alone, and they go out with a crash.

use std::any::Any;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use eframe::egui_wgpu::{RenderState, wgpu};

/// The file, in the data folder.
pub const FILE: &str = "crash.log";
/// Crashes kept.
const KEEP: usize = 5;
/// Largest one crash may take, bytes.
const ENTRY_CAP: usize = 4 * 1024;
/// Largest the file may be, bytes.
const FILE_CAP: usize = 16 * 1024;
/// Most backtrace frames written.
const FRAMES: usize = 24;
/// Longest static message written, characters.
const MESSAGE_CAP: usize = 160;
/// Longest thing kept of what the graphics library says, characters.
const GPU_CAP: usize = 600;
/// Graphics library errors kept for the next crash.
const BACKEND_KEPT: usize = 5;
/// Their last [`BACKEND_KEPT`], newest last.
static BACKEND: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// The adapter in use, once known.
static ADAPTER: OnceLock<String> = OnceLock::new();
/// An entry's line for a panic off the main thread.
pub const BACKGROUND: &str = "thread background";
/// The line that starts each crash.
const MARK: &str = "--- locus crash ---";

/// The message of a panic, only when it is a static string.
#[must_use]
pub fn message_of(payload: &dyn Any) -> Option<String> {
    let text = payload.downcast_ref::<&'static str>()?;
    Some(
        text.chars()
            .filter(|c| !c.is_control())
            .take(MESSAGE_CAP)
            .collect(),
    )
}

/// A source path as Locus's own, without the folders of the machine that
/// built it: from `crates/` on, else the last two parts.
#[must_use]
pub fn short_path(file: &str) -> String {
    let file = file.replace('\\', "/");
    if let Some(i) = file.find("crates/") {
        return file[i..].to_owned();
    }
    let parts: Vec<&str> = file.rsplit('/').take(2).collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

/// The function names of a printed backtrace, without addresses, hashes or
/// the files they are in.
#[must_use]
pub fn frame_names(backtrace: &str) -> Vec<String> {
    backtrace
        .lines()
        .filter_map(|l| {
            let (n, name) = l.trim_start().split_once(':')?;
            n.chars().all(|c| c.is_ascii_digit()).then_some(())?;
            let name = name.trim();
            // `name::h0123456789abcdef`: the hash tells nothing.
            let name = match name.rsplit_once("::h") {
                Some((head, hash)) if hash.len() == 16 => head,
                _ => name,
            };
            Some(name.chars().filter(|c| !c.is_control()).collect())
        })
        .take(FRAMES)
        .collect()
}

/// `seconds` after 1970 as `YYYY-MM-DD HH:MM:SS UTC`.
#[must_use]
fn utc(seconds: u64) -> String {
    let (days, day) = (seconds / 86_400, seconds % 86_400);
    // Days to a calendar date (Howard Hinnant's `civil_from_days`).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        day / 3600,
        day / 60 % 60,
        day % 60
    )
}

/// The time now, for a crash entry.
fn now() -> String {
    utc(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()))
}

/// One crash as text.
#[must_use]
pub fn entry(
    version: &str,
    location: Option<(&str, u32, u32)>,
    message: Option<&str>,
    frames: &[String],
) -> String {
    let mut out = format!(
        "{MARK}\nwhen {}\nsystem {} {}\nversion {version}\n",
        now(),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    if let Some((file, line, col)) = location {
        out.push_str(&format!("at {}:{line}:{col}\n", short_path(file)));
    }
    if let Some(m) = message {
        out.push_str(&format!("message {m}\n"));
    }
    for f in frames {
        out.push_str(&format!("  {f}\n"));
    }
    if out.len() > ENTRY_CAP {
        // Cut on a character boundary.
        let mut end = ENTRY_CAP;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push('\n');
    }
    out
}

/// The log with `new` added: the last [`KEEP`] crashes, and under
/// [`FILE_CAP`] bytes whatever the old file held.
#[must_use]
pub fn append(old: &str, new: &str) -> String {
    let mut crashes: Vec<String> = Vec::new();
    for line in old.lines() {
        if line == MARK {
            crashes.push(String::new());
        }
        // Anything before the first mark isn't ours.
        if let Some(last) = crashes.last_mut() {
            last.push_str(line);
            last.push('\n');
        }
    }
    crashes.push(new.to_owned());
    let skip = crashes.len().saturating_sub(KEEP);
    let mut crashes: Vec<String> = crashes.into_iter().skip(skip).collect();
    while crashes.len() > 1 && crashes.iter().map(String::len).sum::<usize>() > FILE_CAP {
        crashes.remove(0);
    }
    crashes.concat()
}

/// Add a crash to the log in `dir`. Never panics; failures are ignored.
fn write_entry(dir: &Path, new: &str) {
    let path = dir.join(FILE);
    // Bounded read: a log that grew some other way isn't read whole.
    let old = std::fs::read(&path)
        .ok()
        .map(|b| b.into_iter().take(4 * FILE_CAP).collect::<Vec<u8>>())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let text = append(&old, new);
    // Written beside it and renamed, so a crash while writing keeps the old.
    let tmp = dir.join(format!("{FILE}.tmp"));
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Which build this is: the version and the git commit it was made from
/// (`unknown` when the build couldn't tell).
#[must_use]
pub fn build() -> String {
    format!(
        "{} commit {}",
        env!("CARGO_PKG_VERSION"),
        env!("LOCUS_GIT_HASH")
    )
}

/// Note a failure that isn't a panic, such as a window that couldn't be
/// made. The message is static, so it holds nothing of the user's.
#[cfg(windows)]
pub fn note(dir: Option<PathBuf>, message: &'static str) {
    if let Some(d) = dir {
        write_entry(&d, &entry(&build(), None, Some(message), &[]));
    }
}

/// The newest dated crash in `dir`, for the report window (#927): when it
/// happened and the entry's lines. None where the log is missing, unreadable
/// or holds no dated crash.
#[must_use]
pub fn newest(dir: &Path) -> Option<(String, String)> {
    let bytes = std::fs::read(dir.join(FILE)).ok()?;
    let start = bytes.len().saturating_sub(FILE_CAP);
    let text = String::from_utf8_lossy(&bytes[start..]);
    text.rsplit(MARK).find_map(|entry| {
        let entry = entry.trim_matches(['\r', '\n']);
        let when = entry.lines().find_map(|l| l.strip_prefix("when "))?;
        Some((when.to_owned(), entry.to_owned()))
    })
}

/// This build, system and graphics adapter as entry lines, for a report
/// with no crash entry.
#[must_use]
pub fn this_locus() -> String {
    let mut out = format!(
        "version {}\nsystem {} {}\n",
        build(),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    if let Some(a) = ADAPTER.get() {
        let _ = writeln!(out, "adapter {a}");
    }
    out
}

/// What the graphics library said, on one line, capped, with paths cut out.
///
/// wgpu's messages can quote the labels of what they are about. Ours are
/// the fixed `locus-blend`, and egui's are fixed words, numbers and filter
/// modes, so none holds a file name, layer name or other document text.
#[must_use]
fn clean(text: &str) -> String {
    text.lines()
        .map(without_paths)
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(GPU_CAP)
        .collect()
}

/// `line` with each path, and what follows it, replaced by `...`: a path may
/// hold spaces, so nothing after its start is trusted, up to the closing
/// quote where it is quoted and else the end of the line.
pub(crate) fn without_paths(line: &str) -> String {
    const QUOTES: [char; 3] = ['\'', '"', '`'];
    let before_word = |c: char| c.is_whitespace() || c == '(' || c == '=' || QUOTES.contains(&c);
    let starts_word = |i: usize| line[..i].chars().next_back().is_none_or(before_word);
    let found = line
        .char_indices()
        .find(|&(i, c)| c == '\\' || (c == '/' && starts_word(i)) || line[i..].starts_with(":/"));
    let Some((at, _)) = found else {
        return line.to_owned();
    };
    let start = line[..at]
        .char_indices()
        .rfind(|&(_, c)| before_word(c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    let rest = line[..start]
        .chars()
        .next_back()
        .filter(|c| QUOTES.contains(c))
        .and_then(|q| line[at..].rfind(q))
        .map_or(String::new(), |i| without_paths(&line[at + i..]));
    format!("{}...{rest}", &line[..start])
}

/// The adapter in one line: what draws, through which API, with which driver.
fn adapter_line(info: &wgpu::AdapterInfo) -> String {
    clean(&format!(
        "{:?} {:?} {}, driver {} {}",
        info.backend, info.device_type, info.name, info.driver, info.driver_info
    ))
}

/// Keeps what `wgpu_hal` and `wgpu_core` report as errors. Every other
/// target is dropped: Locus's own, egui's and anything else.
struct BackendErrors;

impl log::Log for BackendErrors {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Error
            && ["wgpu_hal", "wgpu_core"].iter().any(|c| {
                metadata
                    .target()
                    .strip_prefix(c)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
            })
    }

    /// Called from inside graphics calls: it never panics and never waits.
    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut said = String::new();
        // A message that can't be written out is kept as far as it got.
        let _ = write!(said, "{}", record.args());
        let said = clean(&said);
        if let Ok(mut kept) = BACKEND.try_lock() {
            if kept.len() >= BACKEND_KEPT {
                kept.pop_front();
            }
            kept.push_back(said);
        }
    }

    fn flush(&self) {}
}

/// Start keeping the graphics library's errors (#925). Where a logger is
/// already set, that one stays and nothing is kept.
pub fn keep_backend_errors() {
    static LOGGER: BackendErrors = BackendErrors;
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Error);
    }
}

/// What is known of the graphics, as lines of a crash entry.
fn graphics_lines() -> String {
    let mut out = String::new();
    if let Some(a) = ADAPTER.get() {
        let _ = writeln!(out, "adapter {a}");
    }
    if let Ok(kept) = BACKEND.try_lock() {
        for said in kept.iter() {
            let _ = writeln!(out, "backend said: {said}");
        }
    }
    out
}

/// A graphics failure as a crash of its own.
fn gpu_entry(what: &str) -> String {
    let mut out = entry(&build(), None, None, &[]);
    out.push_str(&format!("{what}\n"));
    out.push_str(&graphics_lines());
    out
}

/// Record why the graphics device fails (#925). A lost device is silent in
/// wgpu until something needs it, and the panic then says nothing of why.
pub fn watch_gpu(rs: &RenderState, dir: fn() -> Option<PathBuf>) {
    let _ = ADAPTER.set(adapter_line(&rs.adapter.get_info()));
    let note = move |what: String| {
        if let Some(d) = dir() {
            write_entry(&d, &gpu_entry(&what));
        }
    };
    rs.device.set_device_lost_callback(move |reason, message| {
        // `Destroyed` is our own shutting down.
        if reason != wgpu::DeviceLostReason::Destroyed {
            note(format!(
                "graphics device lost: {reason:?}: {}",
                clean(&message)
            ));
        }
    });
    // wgpu's own handler panics with a message the hook can't keep: write it
    // first, then stop as before.
    #[expect(clippy::panic, reason = "what wgpu's default handler does")]
    rs.device.on_uncaptured_error(Arc::new(move |e| {
        note(format!("graphics error: {}", clean(&e.to_string())));
        panic!("wgpu error: {e}");
    }));
}

/// Write what a panic gives to the log in `dir`.
fn record(dir: &Path, info: &std::panic::PanicHookInfo<'_>) {
    let backtrace = std::backtrace::Backtrace::force_capture().to_string();
    let mut text = entry(
        &build(),
        info.location().map(|l| (l.file(), l.line(), l.column())),
        message_of(info.payload()).as_deref(),
        &frame_names(&backtrace),
    );
    // Locus carries on after a panic off the main thread, so the report
    // (#927) mustn't say it closed.
    if std::thread::current().name() != Some("main") {
        text.push_str(BACKGROUND);
        text.push('\n');
    }
    text.push_str(&graphics_lines());
    write_entry(dir, &text);
}

/// Install the hook. `dir` says where the data folder is when a panic
/// happens. The previous hook still runs.
pub fn install(dir: fn() -> Option<PathBuf>) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // A panic while writing the log must not start another.
        static WRITING: AtomicBool = AtomicBool::new(false);
        if !WRITING.swap(true, Ordering::SeqCst) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(d) = dir() {
                    record(&d, info);
                }
            }));
            WRITING.store(false, Ordering::SeqCst);
        }
        previous(info);
    }));
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locus-crash-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Only a static message is written: a formatted one (a `String`) or
    /// any other payload could hold the user's text, names or paths.
    #[test]
    fn only_a_static_message_is_kept() {
        assert_eq!(
            message_of(&"called `Option::unwrap()` on a `None` value").as_deref(),
            Some("called `Option::unwrap()` on a `None` value")
        );
        let formatted = format!("no such file: {}", "C:\\Users\\someone\\Secret plan.locus");
        assert_eq!(message_of(&formatted), None);
        assert_eq!(message_of(&42_u32), None);
        // Control characters and length are bounded.
        let long: &'static str = Box::leak("x\ny".repeat(500).into_boxed_str());
        let m = message_of(&long).unwrap();
        assert!(!m.contains('\n') && m.chars().count() <= MESSAGE_CAP);
    }

    /// What the graphics library says is kept on one line, short, and
    /// without paths, spaces and all.
    #[test]
    fn graphics_words_lose_paths_and_length() {
        let said = clean("Validation Error\n  Caused by: GL/SSE2 (4/4)");
        assert_eq!(said, "Validation Error Caused by: GL/SSE2 (4/4)");
        for (from, to) in [
            (r"open C:\A B C\x.dll failed", "open ..."),
            (r"open 'C:\A B C\x.dll' failed", "open '...' failed"),
            (r#"at "/home/some one/x y" now"#, r#"at "..." now"#),
            (r"C:\Bob's own\x", "..."),
            ("see file:/a b\nthen this", "see ... then this"),
            (r"lib=\\server\a share\x", "lib=..."),
        ] {
            assert_eq!(clean(from), to, "{from}");
        }
        assert_eq!(clean(&"word ".repeat(500)).chars().count(), GPU_CAP);
        let e = gpu_entry("graphics device lost: Unknown: Parent device is lost");
        assert!(
            e.starts_with(MARK) && e.contains("device lost: Unknown"),
            "{e}"
        );
    }

    /// Only the graphics library's errors are kept, the last few, and they
    /// go out with the next crash entry.
    #[test]
    fn backend_errors_are_kept_for_the_next_crash() {
        use log::Log as _;
        let say = |target: &str, level: log::Level, text: &str| {
            BackendErrors.log(
                &log::Record::builder()
                    .target(target)
                    .level(level)
                    .args(format_args!("{text}"))
                    .build(),
            );
        };
        for target in [
            "locus",
            "egui_wgpu::renderer",
            "wgpu",
            "wgpu_halfway",
            "eframe",
        ] {
            say(target, log::Level::Error, "not the graphics library's");
        }
        say("wgpu_core::device", log::Level::Warn, "only a warning");
        for k in 0..8 {
            say(
                "wgpu_hal::auxil::dxgi",
                log::Level::Error,
                &format!("Present {k} failed: 0x887A0005 in C:\\a b\\x"),
            );
        }
        let e = gpu_entry("graphics device lost");
        assert!(
            e.contains("backend said: Present 7 failed: 0x887A0005 in ..."),
            "{e}"
        );
        assert_eq!(e.matches("backend said:").count(), BACKEND_KEPT, "{e}");
        assert!(
            !e.contains("not the graphics") && !e.contains("warning"),
            "{e}"
        );
    }

    /// The labels wgpu can quote back are fixed words (see [`clean`]).
    #[test]
    fn our_graphics_labels_are_fixed() {
        let ours = include_str!("views/canvas/blend_gpu.rs");
        let labels = ours.matches("label:").count();
        assert!(labels > 0);
        assert_eq!(
            ours.matches(r#"label: Some("locus-blend")"#).count(),
            labels
        );
    }

    #[test]
    fn times_are_written_as_utc_dates() {
        assert_eq!(utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc(951_782_400), "2000-02-29 00:00:00 UTC");
        assert_eq!(utc(1_798_761_599), "2026-12-31 23:59:59 UTC");
        let e = entry("1", None, None, &[]);
        assert!(e.contains("\nwhen 2") && e.contains("\nsystem "), "{e}");
    }

    /// The build line names the commit: hex only, or `unknown`.
    #[test]
    fn the_build_names_its_commit() {
        let b = build();
        let hash = b.rsplit(' ').next().unwrap();
        assert!(
            hash == "unknown" || (hash.len() == 8 && hash.chars().all(|c| c.is_ascii_hexdigit())),
            "{b}"
        );
    }

    #[test]
    fn paths_lose_the_build_machines_folders() {
        assert_eq!(
            short_path("C:\\Users\\adria\\src\\Locus\\crates\\locus-app\\src\\constrain.rs"),
            "crates/locus-app/src/constrain.rs"
        );
        assert_eq!(
            short_path("/home/me/.cargo/registry/src/x/winit-0.30/src/lib.rs"),
            "src/lib.rs"
        );
        assert_eq!(short_path("lib.rs"), "lib.rs");
    }

    #[test]
    fn frames_are_names_only() {
        let bt = [
            format!("{:>4}: locus::constrain::plan::h0123456789abcdef", 0),
            format!("{:>14}at ./crates/locus-app/src/constrain.rs:168:38", ""),
            format!("{:>4}: std::panicking::begin_panic", 1),
            format!("{:>4}: <unknown>", 2),
        ]
        .join("\n");
        let bt = bt.as_str();
        let f = frame_names(bt);
        assert_eq!(
            f,
            [
                "locus::constrain::plan",
                "std::panicking::begin_panic",
                "<unknown>"
            ]
        );
        assert!(!f.iter().any(|n| n.contains("crates/") || n.contains(".rs")));
        assert!(frame_names(&format!("{:>4}: a\n", 1).repeat(100)).len() <= FRAMES);
    }

    #[test]
    fn an_entry_says_where_and_nothing_of_the_document() {
        let e = entry(
            "0.1.0",
            Some((
                "C:\\Users\\adria\\x\\crates\\locus-app\\src\\constrain.rs",
                168,
                38,
            )),
            None,
            &["locus::constrain::plan".to_owned()],
        );
        assert!(e.starts_with(MARK));
        assert!(
            e.contains("version 0.1.0")
                && e.contains("at crates/locus-app/src/constrain.rs:168:38")
        );
        assert!(!e.contains("adria") && !e.contains("message"));
        // One crash is capped, on a character boundary.
        let big = entry("1", None, None, &vec!["é".repeat(1000); 20]);
        assert!(big.len() <= ENTRY_CAP + 1);
    }

    #[test]
    fn the_log_keeps_the_last_few_under_a_cap() {
        let mut log = String::new();
        for k in 0..20 {
            log = append(&log, &entry(&format!("v{k}"), None, None, &[]));
        }
        assert_eq!(log.matches(MARK).count(), KEEP);
        assert!(log.contains("version v19") && !log.contains("version v14"));
        // Big entries push older ones out to stay under the file cap.
        let mut log = String::new();
        let frames = vec!["f".repeat(150); 24];
        for k in 0..10 {
            log = append(&log, &entry(&format!("v{k}"), None, None, &frames));
        }
        assert!(log.len() <= FILE_CAP, "{} bytes", log.len());
        assert!(log.contains("version v9"));
        // Junk in the old file is dropped, never kept or fatal.
        let log = append("not ours\nat C:\\Users\\x\n", &entry("v", None, None, &[]));
        assert_eq!(log.matches(MARK).count(), 1);
        assert!(!log.contains("not ours"));
    }

    #[test]
    fn writing_never_panics_and_keeps_the_file_small() {
        let dir = scratch("write");
        for k in 0..30 {
            write_entry(&dir, &entry(&format!("v{k}"), None, None, &[]));
        }
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert_eq!(text.matches(MARK).count(), KEEP);
        assert!(!dir.join(format!("{FILE}.tmp")).exists());
        // A folder that isn't there, or is a file: ignored.
        write_entry(&dir.join("missing").join("deeper"), "x");
        write_entry(&dir.join(FILE), "x");
    }

    /// A real panic, through the real hook, lands in the folder it is told:
    /// with its place and static message, and not with a formatted one.
    #[test]
    fn a_panic_is_written_where_the_data_folder_is() {
        use std::sync::Mutex;
        static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
        let dir = scratch("hook");
        *DIR.lock().unwrap() = Some(dir.clone());
        install(|| DIR.lock().ok().and_then(|d| d.clone()));
        let _ = std::thread::spawn(|| {
            let none: Option<u8> = std::hint::black_box(None);
            none.unwrap();
        })
        .join();
        let _ = std::thread::spawn(|| {
            // Not folded into a literal by the compiler: a real formatted message.
            let name = std::hint::black_box("C:\\Users\\someone\\plan.locus");
            panic!("secret {name}");
        })
        .join();
        // Back to the hook the test harness had.
        drop(std::panic::take_hook());
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(text.contains("crash_log.rs"), "{text}");
        assert!(text.lines().any(|l| l == BACKGROUND), "{text}");
        assert!(text.contains("called `Option::unwrap()` on a `None` value"));
        assert!(
            !text.contains("secret") && !text.contains("someone"),
            "{text}"
        );
    }
}
