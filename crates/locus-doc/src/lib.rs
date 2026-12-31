// SPDX-License-Identifier: AGPL-3.0-or-later

//! Document model, layers, IDs, the serialisable command API with undo/redo,
//! and the `.locus` format (SPEC §4, §10, §11).
//!
//! Core crate: no GUI deps, no filesystem/thread/clock use, builds for wasm32.

// Tests may unwrap; library code may not (CLAUDE.md, Code Style).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod boolean;
pub mod brush;
pub mod brush_art;
pub mod command;
pub mod constraint;
pub mod corner;
mod cut_lines;
pub mod delete;
mod depends;
pub mod document;
pub mod ellipse;
mod empty_kept;
mod end_gaps;
pub mod entity;
pub mod error;
pub mod expand;
pub mod explode;
pub mod expr;
mod faces;
pub mod file;
pub mod follow;
pub mod for_export;
pub mod generated;
pub mod gradient;
pub mod halftone;
pub mod holes;
pub mod ids;
pub mod image;
pub mod insert;
pub mod joins;
pub mod layer_links;
pub mod modify;
mod moved;
pub mod offset;
pub mod operation;
pub mod params;
pub mod path_pattern;
pub mod path_text;
pub mod pattern;
pub mod pieces;
pub mod recipe;
pub mod reference;
pub mod region_fill;
pub mod regions;
pub mod shapes;
pub mod solve;
pub mod stored;
pub mod strokes;
pub mod style;
pub mod text;
pub mod text_regions;
pub mod transform;

#[cfg(test)]
mod kept_tests;
#[cfg(test)]
mod testutil;

pub use boolean::{Boolean, BooleanError, Picked, PickedArea};
pub use command::{Applied, Command, Editor, History, LayerProps, MAX_HISTORY};
pub use constraint::{Constraint, Dimension, Edge};
pub use document::{
    Document, EntityStore, Layer, LayerDeletion, MAX_PLACEMENT_MM, Parameter, View,
    check_placement, check_profile_id,
};
pub use entity::{Entity, EntityKind, Geom};
pub use error::DocError;
pub use explode::Exploded;
pub use file::FileError;
pub use ids::{BooleanId, BrushId, ConstraintId, EntityId, LayerId, RecipeId};
pub use image::{ImageFormat, ImagePlacement, RefImage};
pub use layer_links::{BlendMode, RegionLinks};
pub use locus_stroke::{
    Align, ArtColour, ArtFit, ArtSeg, ArtShape, Artwork, Brush, BrushKind, BrushUse, Cap, Dash,
    DashAlign, Join, LineStyle, PatternFit, ProfilePreset, ScatterSide, Span, StrokeLayer, Taper,
    Variation, WidthPoint, WidthProfile,
};
pub use operation::{
    Compensation, CutParams, DragKnifeParams, EngraveMode, EngraveParams, Operation, OperationKind,
    Overlap,
};
pub use recipe::{
    Axis, LinearDir, MAX_INSTANCE_ENTITIES, MAX_INSTANCES, Recipe, RecipeKind, Rotation, Spread,
};
pub use solve::{ConstraintGroup, DragFrame, LockReport, Sketcher, SolveState, Status};
pub use style::{DEFAULT_WIDTH, Fill, PlotFill, Stroke, StrokeStyles, Style, StylePatch};
pub use text::TextData;
