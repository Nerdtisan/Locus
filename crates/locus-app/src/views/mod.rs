// SPDX-License-Identifier: AGPL-3.0-or-later
//! Views (design §7.3): one module per pane. A view keeps only transient
//! widget state (a half-typed name, which row is expanded); everything else
//! lives in [`crate::state::AppState`]. Views never mutate the document
//! directly: they run a `locus_doc::Command` through
//! `AppState::apply_reporting` or run a registry action (SPEC §11).

pub mod browser;
pub(crate) mod brush_ui;
pub mod brushes;
pub mod canvas;
mod colour_wheel;
pub mod colours;
mod colours_make;
pub mod constraints;
pub(crate) mod gradient_ui;
pub(crate) mod halftone_ui;
pub mod history;
pub mod icons;
pub mod layers;
pub mod library_io;
pub mod machine_panel;
pub mod machine_profile;
pub mod marking_menu;
pub mod nav_bar;
pub mod objects;
pub mod op_chip;
pub mod palette;
pub mod parameters;
pub mod preferences;
pub mod properties;
pub mod recipes;
pub mod ribbon;
pub mod shortcuts;
pub mod style;
mod style_presets;
pub mod text_ui;
pub mod tool_options;
pub mod tool_search;
pub mod trace;
