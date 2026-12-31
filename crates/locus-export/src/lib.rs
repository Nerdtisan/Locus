// SPDX-License-Identifier: AGPL-3.0-or-later

//! Export pipeline and SVG/PDF/DXF/PNG writers (SPEC §8). Core crate: returns
//! bytes, never touches the filesystem; must build for wasm32.
//!
//! Stages, each a plain function over [`ExportModel`] so every writer shares
//! them: [`collect`] → [`autofix`] (optional) → [`apply_operations`] (kerf,
//! blade offset, hatch) → [`validate`] → [`order`] → writer.

// Tests may unwrap; library code may not (CLAUDE.md, Code Style).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod boolean_convert;
pub mod brushes;
pub mod covered;
pub mod dxf;
pub mod exporter;
pub mod fix;
pub mod gpu_scene;
pub mod gradient;
pub mod gradient_expand;
pub mod gradient_hatch;
pub mod halftone;
pub mod layers;
pub mod library;
pub(crate) mod marks;
pub mod ops;
pub mod order;
pub mod overlap;
pub mod pdf;
pub mod pieces;
pub mod pipeline;
pub mod plot;
pub mod png;
pub mod prepare;
pub mod profile;
pub mod svg;
pub mod validate;
pub mod zip;

pub use covered::{LeaveOut, leave_out_for};
pub use dxf::{to_dxf, to_dxf_model};
pub use exporter::{
    DxfExporter, ExportError, Exported, Exporter, PdfExporter, Registry, SvgExporter,
};
pub use fix::{Fix, FixKind, autofix};
pub use layers::{LayerFile, file_names, split_layers};
pub use marks::{DotBudget, MANY_CUT, cut_dots, dot_note, over_words};
pub use ops::apply_operations;
pub use order::{order, travel_length};
pub use pdf::{to_pdf, to_pdf_model, to_pdf_model_compressed};
pub use pipeline::{
    DotNote, ExportFill, ExportLayer, ExportModel, ExportPath, GradientsAs, HoleNote, LeftOutNote,
    LostFill, PathSeg, Shape, chain, collect, engraves_hatch, no_hatch_settings_note,
};
pub use png::{Background, PngExporter, PngOptions, Resolution, to_png_model};
pub use prepare::{Prepared, prepare, prepare_export, prepare_for, prepare_with, stops_export};
pub use profile::{Bed, Defaults, MachineProfile, Origin, ProfileError, ProfileUnits};
pub use svg::{to_svg, to_svg_model};
pub use validate::{Issue, IssueKind, Report, Severity, validate, validate_for};
pub use zip::{ZipError, zip};
