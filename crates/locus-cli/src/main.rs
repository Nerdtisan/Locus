// SPDX-License-Identifier: AGPL-3.0-or-later

//! Headless validate/export tool used by tests and CI (SPEC §3, §15.8, §16.2).
//!
//! Exit codes: 0 success, 1 the input or output could not be processed,
//! 2 bad command line. Error messages never echo file names or contents.

use anyhow::{Context, Result, bail};
use locus_doc::{Document, EntityKind, Sketcher, Status};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod mcp;
mod plugin;

const USAGE: &str = "\
usage:
  locus-cli info <file.lcs>
  locus-cli validate <file.lcs> [--fix] [--plugin <file.locusplugin>]... [--plugins <dir>]
  locus-cli profiles
  locus-cli export <file.lcs> (--format <id> | --profile <id> | --profile-file <profile.json>) [--per-layer]
                   --out <file> [--fix] [--force]
                   [--dpi <n> | --width-px <n>] [--background transparent|white]
                   [--gradients gradient|lines|both] [--leave-out-covered] [--no-compress]
                   [--plugin <file.locusplugin>]... [--plugins <dir>]
  locus-cli plugin pack --manifest <plugin.toml> --wasm <file.wasm> --out <file.locusplugin>
                        [--readme <README.md>] [--icon <icon.png>]
  locus-cli plugin run <file.locusplugin | id> [--params <params.ron>] --out <file>
                       [--format svg|pdf|dxf] [--plugins <dir>] [--force] [--no-compress]
  locus-cli mcp --doc <file.lcs> [--scopes read,write,export] [--plugins <dir>]

profiles lists the built-in machine profiles (SPEC §7). export --profile applies one:
its format, colours and bed check; --profile-file loads one from a .json file.
Without them, export uses the document's own machine profile (a built-in one).
validate prints errors and warnings and exits 1 when errors remain.
--fix applies the safe auto-fixes to the exported geometry (never to the file).
export refuses to write when errors remain unless --force is given. Formats:
svg, pdf, dxf, png, plus those of exporter plugins given with --plugin (a file) or
--plugins (an installed-plugins folder). Validator plugins given the same way
add their findings to validate and export; their errors block export too.
--dpi (default 300) or --width-px sets a PNG's resolution; --background its
background (default transparent). They apply to --format png only.
--gradients (svg, pdf, png) writes each gradient as it says (the default), as the
hatch lines of its own hatch settings, or both; a gradient with no hatch settings
stays a gradient, and a warning says how many.
--leave-out-covered leaves the hidden parts of covered Draw lines out of the
file, as the app's Export window does, and says how many lines on stderr.
A PDF is compressed by default; --no-compress writes its streams plain.
A drawing may end in .lcs or .locus.
plugin pack wraps a wasm32 build of a plugin into a checked .locusplugin.
plugin run runs a generator headlessly and exports its output; params.ron is
`(key: value, ...)`, and keys left out take the plugin's defaults.
mcp serves the MCP protocol on stdin/stdout for an AI client (SPEC §16).
--scopes grants read (default), write and export; `save` writes only to the
--doc file, and `export` returns bytes without writing a file.";

/// Largest input read, matching the file loader's own cap (SPEC §10).
const MAX_INPUT_BYTES: u64 = locus_doc::file::MAX_FILE_BYTES as u64;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Usage(msg)) => {
            eprintln!("error: {msg}\n{USAGE}");
            ExitCode::from(2)
        }
        Err(CliError::Failed(e)) => {
            eprintln!("error: {e:#}");
            ExitCode::from(1)
        }
    }
}

enum CliError {
    Usage(String),
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for CliError {
    fn from(e: anyhow::Error) -> Self {
        CliError::Failed(e)
    }
}

fn run(args: &[String]) -> Result<(), CliError> {
    match args.first().map(String::as_str) {
        Some("info") => {
            let [_, file] = args else {
                return Err(CliError::Usage("info takes exactly one file".into()));
            };
            let doc = read_document(Path::new(file))?;
            let mut out = std::io::stdout().lock();
            write_info(&mut out, &doc).context("cannot write to stdout")?;
            Ok(())
        }
        Some("validate") => {
            let opts = ValidateOpts::parse(&args[1..]).map_err(CliError::Usage)?;
            let doc = read_document(&opts.input)?;
            let prepared = locus_export::prepare(&doc, opts.fix);
            let found = plugin::validator_findings(
                &opts.plugin_files,
                opts.plugins_dir.as_deref(),
                &prepared.model,
            )?;
            let mut out = std::io::stdout().lock();
            write_report(&mut out, &prepared, &found).context("cannot write to stdout")?;
            if prepared.blocked() || locus_plugin_host::validators::has_errors(&found) {
                return Err(CliError::Failed(anyhow::anyhow!("validation found errors")));
            }
            Ok(())
        }
        Some("profiles") => {
            if args.len() != 1 {
                return Err(CliError::Usage("profiles takes no arguments".into()));
            }
            let mut out = std::io::stdout().lock();
            write_profiles(&mut out).context("cannot write to stdout")?;
            Ok(())
        }
        Some("export") => {
            let mut opts = ExportOpts::parse(&args[1..]).map_err(CliError::Usage)?;
            let mut profile = opts.load_profile()?;
            // No format and no profile: the document's own machine profile
            // decides (SPEC §7, #419). Only built-ins are known here.
            if profile.is_none() && opts.format.is_none() {
                let doc = read_document(&opts.input)?;
                if let Some(id) = doc.profile() {
                    profile = Some(locus_export::profile::find(id, &[]).ok_or_else(|| {
                        CliError::Usage(format!(
                            "the document's machine profile `{id}` is not built in:                              pass --profile-file <profile.json> or --format"
                        ))
                    })?);
                }
            }
            if let Some(p) = &profile {
                match &opts.format {
                    Some(f) if f != &p.format => {
                        return Err(CliError::Usage(format!(
                            "--format `{f}` conflicts with the profile's format `{}`",
                            p.format
                        )));
                    }
                    _ => opts.format = Some(p.format.clone()),
                }
            }
            let Some(format) = opts.format.clone() else {
                return Err(CliError::Usage(
                    "--format, --profile or --profile-file is required                      (or a document with a machine profile)"
                        .into(),
                ));
            };
            let mut registry = plugin::exporters(&opts.plugin_files, opts.plugins_dir.as_deref())?;
            if format == "pdf" {
                let compress = !opts.no_compress;
                registry.register(Box::new(locus_export::PdfExporter { compress }));
            } else if opts.no_compress {
                return Err(CliError::Usage(
                    "--no-compress applies to --format pdf only".into(),
                ));
            }
            match (format.as_str(), opts.png) {
                ("png", Some(o)) => {
                    registry.register(Box::new(locus_export::PngExporter { options: o }))
                }
                ("png", None) => {}
                (_, Some(_)) => {
                    return Err(CliError::Usage(
                        "--dpi, --width-px and --background apply to --format png only".into(),
                    ));
                }
                _ => {}
            }
            if opts.gradients.is_some() && !matches!(format.as_str(), "svg" | "pdf" | "png") {
                return Err(CliError::Usage(
                    "--gradients applies to --format svg, pdf and png only".into(),
                ));
            }
            if registry.get(&format).is_none() {
                return Err(CliError::Usage(format!(
                    "unsupported format `{}` (one of: {})",
                    format,
                    registry.ids().join(", ")
                )));
            }
            let doc = read_document(&opts.input)?;
            // An explicit --format still gets the document's profile colours,
            // hairlines and bed check, as the app does (#419).
            let profile = profile.or_else(|| {
                doc.profile()
                    .and_then(|id| locus_export::profile::find(id, &[]))
            });
            let prepared = locus_export::prepare_export(
                &doc,
                opts.fix,
                profile.as_ref(),
                opts.gradients.unwrap_or_default(),
                locus_export::leave_out_for(&format, profile.as_ref(), opts.leave_out_covered),
            );
            if prepared.unhatched > 0 {
                eprintln!(
                    "warning: {}",
                    locus_export::no_hatch_settings_note(prepared.unhatched)
                );
            }
            for (id, n) in prepared.model.lost_halftones(&format, None) {
                eprintln!(
                    "warning: {n} halftone area(s) on layer {id} left out: halftones go out in \
                     SVG, PDF and PNG only, and not with a machine profile"
                );
            }
            for (.., e) in &prepared.model.too_many_dots {
                eprintln!("warning: halftone left out: {e}");
            }
            let found = plugin::validator_findings(
                &opts.plugin_files,
                opts.plugins_dir.as_deref(),
                &prepared.model,
            )?;
            let blocked = prepared.blocked() || locus_plugin_host::validators::has_errors(&found);
            if locus_export::stops_export(blocked, opts.force) {
                let mut err = std::io::stderr().lock();
                let _ = write_report(&mut err, &prepared, &found);
                return Err(CliError::Failed(anyhow::anyhow!(
                    "export blocked by validation errors (use --fix, or --force to export anyway)"
                )));
            }
            let exporter = registry.get(&format).context("unknown export format")?;
            let exported = exporter
                .export(&prepared.model)
                .map_err(|e| anyhow::anyhow!("export failed: {e}"))?;
            if opts.per_layer {
                let files = locus_export::split_layers(&prepared.model);
                if files.is_empty() {
                    return Err(CliError::Failed(anyhow::anyhow!(
                        "nothing to export: no layer has exportable geometry"
                    )));
                }
                let stem = opts
                    .input
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("design");
                let names = locus_export::file_names(stem, &files, &exported.extension);
                std::fs::create_dir_all(&opts.out).context("cannot create the output folder")?;
                for (file, name) in files.iter().zip(&names) {
                    let one = exporter
                        .export(&file.model)
                        .map_err(|e| anyhow::anyhow!("export failed: {e}"))?;
                    write_file(&opts.out.join(name), &one.bytes)?;
                }
                opts.say_covered(prepared.covered);
                return Ok(());
            }
            write_file(&opts.out, &exported.bytes)?;
            opts.say_covered(prepared.covered);
            Ok(())
        }
        Some("plugin") => plugin::run(&args[1..]),
        Some("mcp") => mcp::run(&args[1..]),
        Some(other) => Err(CliError::Usage(format!("unknown command `{other}`"))),
        None => Err(CliError::Usage("no command given".into())),
    }
}

struct ValidateOpts {
    input: PathBuf,
    fix: bool,
    plugin_files: Vec<PathBuf>,
    plugins_dir: Option<PathBuf>,
}

impl ValidateOpts {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut input = None;
        let mut fix = false;
        let (mut plugin_files, mut plugins_dir) = (Vec::new(), None);
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--fix" => fix = true,
                "--plugin" => {
                    plugin_files.push(PathBuf::from(it.next().ok_or("--plugin needs a value")?))
                }
                "--plugins" => {
                    plugins_dir = Some(PathBuf::from(it.next().ok_or("--plugins needs a value")?));
                }
                s if s.starts_with("--") => return Err(format!("unknown option `{s}`")),
                s => {
                    if input.replace(PathBuf::from(s)).is_some() {
                        return Err("validate takes exactly one input file".into());
                    }
                }
            }
        }
        Ok(Self {
            input: input.ok_or("no input file given")?,
            fix,
            plugin_files,
            plugins_dir,
        })
    }
}

struct ExportOpts {
    input: PathBuf,
    out: PathBuf,
    format: Option<String>,
    profile: Option<String>,
    profile_file: Option<PathBuf>,
    fix: bool,
    force: bool,
    per_layer: bool,
    leave_out_covered: bool,
    plugin_files: Vec<PathBuf>,
    plugins_dir: Option<PathBuf>,
    /// PNG settings, if any PNG option was given (#332).
    png: Option<locus_export::PngOptions>,
    /// What SVG, PDF and PNG write gradients as (#649).
    gradients: Option<locus_export::GradientsAs>,
    /// `--no-compress`: a PDF's streams are written plain (#1045).
    no_compress: bool,
}

impl ExportOpts {
    /// The count goes to stderr, so piped output stays clean (#931).
    fn say_covered(&self, lines: usize) {
        if self.leave_out_covered {
            eprintln!("left out the covered parts of {lines} line(s)");
        }
    }

    fn parse(args: &[String]) -> Result<Self, String> {
        let mut input = None;
        let mut out = None;
        let mut format = None;
        let (mut profile, mut profile_file) = (None, None);
        let (mut fix, mut force, mut per_layer) = (false, false, false);
        let (mut plugin_files, mut plugins_dir) = (Vec::new(), None);
        let (mut dpi, mut width_px, mut background) = (None, None, None);
        let mut gradients = None;
        let mut leave_out_covered = false;
        let mut no_compress = false;
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--plugin" => {
                    plugin_files.push(PathBuf::from(it.next().ok_or("--plugin needs a value")?))
                }
                "--plugins" => {
                    plugins_dir = Some(PathBuf::from(it.next().ok_or("--plugins needs a value")?));
                }
                "--leave-out-covered" => leave_out_covered = true,
                "--no-compress" => no_compress = true,
                "--dpi" => {
                    let v = it.next().ok_or("--dpi needs a value")?;
                    let n: f64 = v.parse().map_err(|_| "--dpi needs a number")?;
                    if !(n.is_finite() && n > 0.0) {
                        return Err("--dpi must be a positive number".into());
                    }
                    dpi = Some(n);
                }
                "--width-px" => {
                    let v = it.next().ok_or("--width-px needs a value")?;
                    let n: u32 = v.parse().map_err(|_| "--width-px needs a whole number")?;
                    if n == 0 {
                        return Err("--width-px must be at least 1".into());
                    }
                    width_px = Some(n);
                }
                "--background" => {
                    background = Some(match it.next().map(String::as_str) {
                        Some("transparent") => locus_export::Background::Transparent,
                        Some("white") => locus_export::Background::White,
                        _ => return Err("--background is transparent or white".into()),
                    });
                }
                "--gradients" => {
                    gradients = Some(match it.next().map(String::as_str) {
                        Some("gradient") => locus_export::GradientsAs::Gradient,
                        Some("lines") => locus_export::GradientsAs::Lines,
                        Some("both") => locus_export::GradientsAs::Both,
                        _ => return Err("--gradients is gradient, lines or both".into()),
                    });
                }
                "--format" => format = Some(it.next().ok_or("--format needs a value")?.clone()),
                "--profile" => profile = Some(it.next().ok_or("--profile needs a value")?.clone()),
                "--profile-file" => {
                    profile_file = Some(PathBuf::from(
                        it.next().ok_or("--profile-file needs a value")?,
                    ));
                }
                "--out" => out = Some(PathBuf::from(it.next().ok_or("--out needs a value")?)),
                "--fix" => fix = true,
                "--force" => force = true,
                "--per-layer" => per_layer = true,
                s if s.starts_with("--") => return Err(format!("unknown option `{s}`")),
                s => {
                    if input.replace(PathBuf::from(s)).is_some() {
                        return Err("export takes exactly one input file".into());
                    }
                }
            }
        }
        if profile.is_some() && profile_file.is_some() {
            return Err("use either --profile or --profile-file, not both".into());
        }
        if dpi.is_some() && width_px.is_some() {
            return Err("use either --dpi or --width-px, not both".into());
        }
        let png = (dpi.is_some() || width_px.is_some() || background.is_some()).then(|| {
            let d = locus_export::PngOptions::default();
            locus_export::PngOptions {
                resolution: match (dpi, width_px) {
                    (_, Some(px)) => locus_export::Resolution::Width(px),
                    (Some(n), None) => locus_export::Resolution::Dpi(n),
                    (None, None) => d.resolution,
                },
                background: background.unwrap_or(d.background),
            }
        });
        Ok(Self {
            input: input.ok_or("no input file given")?,
            out: out.ok_or("--out is required")?,
            format,
            profile,
            profile_file,
            fix,
            force,
            per_layer,
            plugin_files,
            plugins_dir,
            no_compress,
            png,
            gradients,
            leave_out_covered,
        })
    }
}

impl ExportOpts {
    /// The machine profile asked for, if any. A custom profile file is
    /// untrusted: it is size-bounded and validated by the model.
    fn load_profile(&self) -> Result<Option<locus_export::MachineProfile>, CliError> {
        if let Some(id) = &self.profile {
            return locus_export::profile::find(id, &[])
                .map(Some)
                .ok_or_else(|| {
                    CliError::Usage(format!("unknown profile `{id}` (see `locus-cli profiles`)"))
                });
        }
        let Some(path) = &self.profile_file else {
            return Ok(None);
        };
        let meta = std::fs::metadata(path).context("cannot read profile file")?;
        if meta.len() > locus_export::profile::MAX_PROFILE_JSON_BYTES as u64 {
            return Err(CliError::Failed(anyhow::anyhow!(
                "profile file is too large"
            )));
        }
        let text = std::fs::read_to_string(path).context("cannot read profile file")?;
        locus_export::MachineProfile::from_json(&text)
            .map(Some)
            .map_err(|e| CliError::Failed(anyhow::anyhow!("{e}")))
    }
}

/// One line per built-in profile: id, export format, bed, name.
fn write_profiles(out: &mut impl std::io::Write) -> std::io::Result<()> {
    for p in locus_export::profile::presets() {
        let bed = p.bed.map_or_else(
            || "-".to_owned(),
            |b| format!("{}x{}mm", b.width_mm, b.height_mm),
        );
        writeln!(out, "{}\t{}\t{}\t{}", p.id, p.format, bed, p.name)?;
    }
    Ok(())
}

/// Fixes applied, then each built-in issue, then validator plugins' findings
/// (#234), then a one-line summary of both.
pub(crate) fn write_report(
    out: &mut impl std::io::Write,
    p: &locus_export::Prepared,
    found: &[locus_plugin_host::validators::PluginFinding],
) -> std::io::Result<()> {
    for f in &p.fixes {
        writeln!(out, "fixed: {}", f.message)?;
    }
    for i in &p.report.issues {
        writeln!(out, "{i}")?;
    }
    for f in found {
        writeln!(out, "{f}")?;
    }
    let c = p.report.counts();
    let plugin_errors = found
        .iter()
        .filter(|f| f.severity == locus_plugin_host::types::Severity::Error)
        .count();
    writeln!(
        out,
        "{} error(s), {} warning(s)",
        c.errors + plugin_errors,
        c.warnings + found.len() - plugin_errors
    )
}

fn read_document(path: &Path) -> Result<Document> {
    let meta = std::fs::metadata(path).context("cannot read input file")?;
    if meta.len() > MAX_INPUT_BYTES {
        bail!("input file is too large");
    }
    let text = std::fs::read_to_string(path).context("cannot read input file (not UTF-8 text?)")?;
    locus_doc::file::load(&text).map_err(|e| anyhow::anyhow!("{e}"))
}

/// Write via temp file + rename so a failure never leaves a truncated output
/// (and never damages an existing file).
fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.context("cannot write output file")
}

fn write_info(out: &mut impl std::io::Write, doc: &Document) -> std::io::Result<()> {
    let sketcher = Sketcher::new(doc.clone());
    let state = sketcher.state();
    let count = |k: EntityKind| {
        doc.entities()
            .iter()
            .filter(|(_, e)| e.geom.kind() == k)
            .count()
    };
    let status = match state.status {
        Status::UnderConstrained => "under-constrained",
        Status::FullyConstrained => "fully-constrained",
        Status::OverConstrained => "over-constrained",
    };
    writeln!(out, "layers: {}", doc.layers().len())?;
    writeln!(out, "entities: {}", doc.entities().len())?;
    writeln!(out, "  points: {}", count(EntityKind::Point))?;
    writeln!(out, "  lines: {}", count(EntityKind::Line))?;
    writeln!(out, "  circles: {}", count(EntityKind::Circle))?;
    writeln!(out, "  arcs: {}", count(EntityKind::Arc))?;
    writeln!(out, "constraints: {}", doc.constraints().len())?;
    writeln!(out, "dof: {}", state.dof)?;
    writeln!(
        out,
        "solve: {}",
        if state.converged {
            "converged"
        } else {
            "not converged"
        }
    )?;
    writeln!(out, "status: {status}")?;
    writeln!(out, "conflicts: {}", state.conflicts.len())?;
    writeln!(out, "redundant: {}", state.redundant.len())
}
