// SPDX-License-Identifier: AGPL-3.0-or-later

//! The report offered after Locus closed unexpectedly (#927), desktop only.
//!
//! It holds the version, the system, the graphics adapter, the newest
//! `crash.log` entry and what the user types, and nothing else: never the
//! drawing, its name or a path (§16.4). Locus sends nothing itself. The
//! window shows the whole text; "Report on GitHub" opens the browser at a
//! filled-in issue with that same text, and the user submits it there.

use std::path::{Path, PathBuf};

use crate::crash_log;
use crate::file_io::recovery::Leftover;

/// In the data folder: the crash and the copies already offered.
const SEEN: &str = "report-offered.txt";
/// Largest of it read.
const SEEN_CAP: usize = 8 * 1024;
/// The new-issue page.
const ISSUES: &str = "https://github.com/Nerdtisan/Locus/issues/new";
/// Longest address handed to the browser, bytes.
const ADDRESS_CAP: usize = 6000;
/// Longest description typed, characters.
pub const DOING_CAP: usize = 2000;
const SHORTENED: &str = "(shortened)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Asked for from the Help menu, not offered after a crash.
    pub by_hand: bool,
    /// Locus itself went down: a panic off the main thread leaves it running.
    closed: bool,
    /// The crash entry's lines, where one was recorded.
    entry: Option<String>,
    /// "What were you doing?"
    pub doing: String,
}

impl Report {
    fn new(by_hand: bool, entry: Option<String>) -> Self {
        // The entry is built without paths; a log changed by hand is cut too.
        let entry = entry.map(|e| {
            e.lines()
                .map(crash_log::without_paths)
                .collect::<Vec<_>>()
                .join("\n")
        });
        Self {
            by_hand,
            closed: true,
            entry,
            doing: String::new(),
        }
    }

    /// What to offer at start-up, given the copies left by earlier runs:
    /// something only for a crash or a copy not offered before, which is
    /// then remembered. A missing or damaged log never stops Locus.
    #[must_use]
    pub fn at_start(data: &Path, copies: &[Leftover]) -> Option<Self> {
        let newest = crash_log::newest(data);
        let (seen_when, seen_copies) = seen(data);
        let names: Vec<String> = copies
            .iter()
            .filter_map(|c| Some(c.copy.file_name()?.to_string_lossy().into_owned()))
            .collect();
        let new_entry = newest
            .as_ref()
            .filter(|(w, _)| Some(w) != seen_when.as_ref());
        // A copy left behind says Locus died, whatever the entry says.
        let new_copy = !names.iter().all(|n| seen_copies.contains(n));
        if new_entry.is_none() && !new_copy {
            return None;
        }
        let mut report = Self::new(false, new_entry.map(|(_, e)| e.clone()));
        report.closed = new_copy
            || !new_entry.is_some_and(|(_, e)| e.lines().any(|l| l == crash_log::BACKGROUND));
        let mut text = String::new();
        if let Some(when) = newest.map(|(w, _)| w).or(seen_when) {
            text = format!("when {when}\n");
        }
        for n in names {
            text.push_str(&format!("copy {n}\n"));
        }
        // Where this can't be written the crash is offered again: no harm.
        let _ = crate::file_io::write_atomic(&data.join(SEEN), text.as_bytes());
        Some(report)
    }

    /// The window opened from the Help menu: the last crash, if any.
    #[must_use]
    pub fn by_hand(data: Option<PathBuf>) -> Self {
        let entry = data.and_then(|d| crash_log::newest(&d)).map(|(_, e)| e);
        Self::new(true, entry)
    }

    /// The issue's title.
    #[must_use]
    pub fn title(&self) -> &'static str {
        if self.by_hand {
            "Problem report"
        } else if !self.closed {
            "Locus ran into a problem"
        } else {
            "Locus closed unexpectedly"
        }
    }

    fn body_of(doing: &str, details: &str) -> String {
        let doing = if doing.trim().is_empty() {
            "(not said)"
        } else {
            doing.trim()
        };
        format!("**What were you doing?**\n{doing}\n\n**Details**\n```\n{details}\n```\n")
    }

    /// The issue's text, short enough for the address: the end of the
    /// backtrace goes first, then the end of what was typed.
    #[must_use]
    pub fn body(&self) -> String {
        let details = self.entry.clone().unwrap_or_else(|| {
            format!("{}No crash details were recorded.", crash_log::this_locus())
        });
        let mut lines: Vec<&str> = details.trim_end().lines().collect();
        let mut doing: String = self.doing.chars().take(DOING_CAP).collect();
        let mut cut = false;
        loop {
            let mut shown = lines.join("\n");
            if cut {
                shown.push('\n');
                shown.push_str(SHORTENED);
            }
            let body = Self::body_of(&doing, &shown);
            if address(self.title(), &body).len() <= ADDRESS_CAP {
                return body;
            }
            cut = true;
            // Backtrace frames are the indented lines.
            if let Some(i) = lines.iter().rposition(|l| l.starts_with("  ")) {
                lines.remove(i);
            } else if !doing.is_empty() {
                let keep = doing.chars().count() * 9 / 10;
                doing = doing.chars().take(keep).collect();
            } else if lines.pop().is_none() {
                return body;
            }
        }
    }

    /// Exactly what is shown, copied and sent.
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}\n\n{}", self.title(), self.body())
    }

    /// The address that opens the filled-in issue.
    #[must_use]
    pub fn address(&self) -> String {
        address(self.title(), &self.body())
    }
}

/// The crash and copies already offered.
fn seen(data: &Path) -> (Option<String>, Vec<String>) {
    let bytes = std::fs::read(data.join(SEEN)).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(SEEN_CAP)]);
    let mut when = None;
    let mut copies = Vec::new();
    for line in text.lines() {
        if let Some(w) = line.strip_prefix("when ") {
            when = Some(w.to_owned());
        } else if let Some(c) = line.strip_prefix("copy ") {
            copies.push(c.to_owned());
        }
    }
    (when, copies)
}

/// Every byte but the unreserved ones (RFC 3986) as `%XX`.
fn encoded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn address(title: &str, body: &str) -> String {
    format!("{ISSUES}?title={}&body={}", encoded(title), encoded(body))
}

/// Open `address` in the user's browser. It is one argument to the system's
/// own opener, never part of a shell command.
///
/// # Errors
/// When the opener can't be started.
pub fn open_in_browser(address: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut c = std::process::Command::new(Path::new(&root).join("System32\\rundll32.exe"));
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(address).spawn().map(drop)
}

/// What the report section remembers between frames.
#[derive(Debug, Default)]
pub struct Shown {
    /// The section is unfolded: the window stays up for it.
    pub open: bool,
    /// The keyboard was in the text box, so Esc was for it.
    pub typing: bool,
    /// What the last button did.
    pub said: Option<&'static str>,
    /// This window has been drawn, and its fold is now the user's.
    placed: bool,
}

/// The folded "Report this" part of the window.
pub fn section(
    ui: &mut egui::Ui,
    report: &mut Report,
    shown: &mut Shown,
    open_address: fn(&str) -> std::io::Result<()>,
) {
    let by_hand = report.by_hand;
    shown.typing = false;
    // egui remembers the fold by its label: each new window starts its own
    // way, folded after a crash and unfolded when asked for (#946).
    let new = !std::mem::replace(&mut shown.placed, true);
    let header = egui::CollapsingHeader::new("Report this problem")
        .default_open(by_hand)
        .open(new.then_some(by_hand))
        .show(ui, |ui| {
            let asked = ui.label("What were you doing?");
            // One height however much is typed: it scrolls (#946).
            let tall = ui.text_style_height(&egui::TextStyle::Body) * 3.0 + 8.0;
            let r = egui::ScrollArea::vertical()
                .id_salt("locus-report-doing")
                .max_height(tall)
                .min_scrolled_height(tall)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut report.doing)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .char_limit(DOING_CAP),
                    )
                })
                .inner;
            let r = r.labelled_by(asked.id);
            shown.typing = r.has_focus() || r.lost_focus();
            ui.label("What the report says");
            egui::Frame::group(ui.style())
                .fill(ui.visuals().extreme_bg_color)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("locus-report-text")
                        .max_height(150.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.monospace(report.text());
                        });
                });
            ui.label("Locus sends nothing itself. Reports on GitHub are public.");
            ui.horizontal(|ui| {
                if ui.button("Report on GitHub").clicked() {
                    shown.said = Some(match open_address(&report.address()) {
                        Ok(()) => "Opened in your browser: read it and submit it there.",
                        Err(_) => "The browser couldn't be opened. Use Copy report.",
                    });
                }
                if ui.button("Copy report").clicked() {
                    ui.ctx().copy_text(report.text());
                    shown.said = Some("Copied.");
                }
            });
            if let Some(said) = shown.said {
                ui.label(said);
            }
        });
    shown.open = header.body_returned.is_some();
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locus-report-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn crash(dir: &Path, when: &str, extra: &str) {
        let log = format!(
            "--- locus crash ---\nwhen {when}\nsystem windows x86_64\nversion 0.1.0 commit 0\n{extra}"
        );
        std::fs::write(dir.join(crash_log::FILE), log).unwrap();
    }

    fn copy(name: &str) -> Leftover {
        Leftover {
            copy: PathBuf::from("C:\\Users\\someone\\recovery").join(name),
            about: crate::file_io::recovery::About {
                name: Some("Secret plan.locus".to_owned()),
                path: Some(PathBuf::from("C:\\Users\\someone\\Secret plan.locus")),
                written: 1,
            },
            file_is_newer: false,
        }
    }

    #[test]
    fn a_crash_is_offered_once() {
        let dir = scratch("once");
        assert_eq!(Report::at_start(&dir, &[]), None, "no log, nothing");
        crash(&dir, "2026-12-27 01:00:00 UTC", "");
        let first = Report::at_start(&dir, &[]).unwrap();
        assert!(first.text().contains("2026-12-27 01:00:00"));
        assert_eq!(Report::at_start(&dir, &[]), None, "not again");
        crash(&dir, "2026-12-27 02:00:00 UTC", "");
        assert!(Report::at_start(&dir, &[]).is_some(), "a new one is");
    }

    /// A killed Locus leaves no entry, only its copy: offered without
    /// details, and not with those of an older crash.
    #[test]
    fn a_left_copy_alone_has_no_details() {
        let dir = scratch("copy");
        crash(&dir, "2026-12-27 01:00:00 UTC", "");
        assert!(Report::at_start(&dir, &[]).is_some());
        let r = Report::at_start(&dir, &[copy("9.locus")]).unwrap();
        assert!(r.text().contains("No crash details were recorded."));
        assert!(!r.text().contains("2026-12-27"));
        assert_eq!(Report::at_start(&dir, &[copy("9.locus")]), None);
    }

    /// Locus wasn't closed by a panic off its main thread, unless it left a
    /// copy behind.
    #[test]
    fn a_background_panic_is_not_called_a_close() {
        let dir = scratch("background");
        crash(&dir, "2026-12-27 01:00:00 UTC", "thread background\n");
        let r = Report::at_start(&dir, &[]).unwrap();
        assert_eq!(r.title(), "Locus ran into a problem");
        crash(&dir, "2026-12-27 02:00:00 UTC", "thread background\n");
        let r = Report::at_start(&dir, &[copy("9.locus")]).unwrap();
        assert_eq!(r.title(), "Locus closed unexpectedly");
        crash(&dir, "2026-12-27 03:00:00 UTC", "");
        let r = Report::at_start(&dir, &[]).unwrap();
        assert_eq!(r.title(), "Locus closed unexpectedly");
    }

    #[test]
    fn a_damaged_log_or_mark_is_no_trouble() {
        let dir = scratch("damaged");
        std::fs::write(dir.join(crash_log::FILE), [0xff_u8, 0, 1, 2]).unwrap();
        std::fs::write(dir.join(SEEN), [0xfe_u8; 100_000]).unwrap();
        assert_eq!(Report::at_start(&dir, &[]), None);
        std::fs::remove_file(dir.join(crash_log::FILE)).unwrap();
        std::fs::create_dir(dir.join(crash_log::FILE)).unwrap();
        assert_eq!(Report::at_start(&dir, &[]), None);
    }

    #[test]
    fn the_report_holds_no_name_or_path() {
        let dir = scratch("private");
        crash(
            &dir,
            "2026-12-27 01:00:00 UTC",
            "at crates/locus-app/src/a.rs:1:2\nbackend said: C:\\Users\\someone\\Secret plan.locus\n",
        );
        let r = Report::at_start(&dir, &[copy("9.locus")]).unwrap();
        let text = r.text();
        for never in ["someone", "Secret", "9.locus", "recovery"] {
            assert!(!text.contains(never), "{never}: {text}");
        }
        assert!(text.contains("crates/locus-app/src/a.rs:1:2"), "{text}");
    }

    #[test]
    fn the_address_is_encoded_and_short_enough() {
        assert_eq!(encoded("a b&c=d#é\n"), "a%20b%26c%3Dd%23%C3%A9%0A");
        let dir = scratch("long");
        let frames = "  locus::a::<B as C>::d\n".repeat(400);
        crash(&dir, "2026-12-27 01:00:00 UTC", &frames);
        let mut r = Report::at_start(&dir, &[]).unwrap();
        for doing in ["short".to_owned(), "é".repeat(DOING_CAP)] {
            r.doing = doing;
            let a = r.address();
            assert!(a.len() <= ADDRESS_CAP, "{}", a.len());
            assert!(a.starts_with("https://github.com/Nerdtisan/Locus/issues/new?title="));
            assert!(a.chars().all(|c| c.is_ascii_graphic()));
            // What is shown is what is sent.
            assert_eq!(a, address(r.title(), &r.body()));
            assert!(r.text().contains("2026-12-27") && r.text().contains(SHORTENED));
        }
        r.doing = "short".to_owned();
        assert!(r.text().contains("short"), "the backtrace goes first");
    }
}
