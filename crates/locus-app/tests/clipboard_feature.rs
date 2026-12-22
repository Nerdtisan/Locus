// SPDX-License-Identifier: AGPL-3.0-or-later

//! The OS clipboard must stay on (#642 a13 run). eframe is built with
//! default features off; without its `clipboard` feature egui-winit keeps
//! copied text in a private string, so Ctrl+C, Ctrl+V and every copy button
//! only work inside Locus. Tests that inject `Event::Paste` cannot see it.

#[test]
fn eframe_keeps_its_clipboard_feature() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let text = std::fs::read_to_string(&manifest).unwrap_or_default();
    let eframe = text
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("eframe = {"))
        .take_while(|l| !l.trim_start().starts_with("egui = "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !eframe.is_empty(),
        "no eframe entry in the workspace Cargo.toml"
    );
    assert!(
        eframe.contains("\"clipboard\""),
        "eframe lost its `clipboard` feature: copy and paste would stop reaching other apps"
    );
}
