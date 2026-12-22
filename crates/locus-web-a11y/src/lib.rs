// SPDX-License-Identifier: AGPL-3.0-or-later

//! Screen reader support for the web build (#843, ADR 0024).
//!
//! The web app draws on a canvas, which a screen reader cannot read. egui can
//! hand a plugin its accessibility tree; this crate keeps a hidden copy of it
//! in the page as ordinary HTML with ARIA roles, and passes clicks back.
//!
//! It is its own crate so that a browser test can run it on a page of its own.
//! Only `locus-app`'s web build may use it; the core crates never do (§3).
//!
//! - [`mirror`]: plain Rust. Turns a tree update into a list of page edits.
//! - `install` (wasm only): the button, the page elements and the events.

pub mod mirror;

#[cfg(target_arch = "wasm32")]
mod dom;
#[cfg(target_arch = "wasm32")]
pub use dom::install;
