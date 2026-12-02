// SPDX-License-Identifier: AGPL-3.0-or-later

//! Desktop + web GUI shell (SPEC §3), on eframe + egui_dock + wgpu (ADR 0001).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod app;
mod chain;
mod constrain;
mod demo;
mod dialog;
mod file_io;
mod font_store;
mod fonts;
mod grid;
mod hit;
mod infer;
mod layout;
#[cfg(not(target_arch = "wasm32"))]
mod mcp;
mod modify_tool;
#[cfg(not(target_arch = "wasm32"))]
mod os_fonts;
#[cfg(not(target_arch = "wasm32"))]
mod plugin_job;
mod plugin_ui;
#[cfg(not(target_arch = "wasm32"))]
mod plugins;
mod render;
mod scene;
mod settings;
mod shapes;
mod state;
mod theme;
mod tool;
mod toolbar;
mod tools;
mod touch;
mod view;
mod views;
#[cfg(target_arch = "wasm32")]
mod web_plugins;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_title("Locus"),
        // #617: see `render::MSAA_SAMPLES`.
        multisampling: render::MSAA_SAMPLES,
        ..Default::default()
    };
    eframe::run_native(
        "locus",
        options,
        Box::new(|cc| {
            let mut app = app::App::new(cc);
            // Dev aid: `locus --stress` opens the 5 000-curve sample.
            if std::env::args().any(|a| a == "--stress") {
                app.load_stress();
            }
            app.open_startup_file(std::env::args());
            Ok(Box::new(app))
        }),
    )
}

#[cfg(target_arch = "wasm32")]
fn main() {
    use wasm_bindgen::JsCast;
    wasm_bindgen_futures::spawn_local(async {
        let Some(canvas) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.get_element_by_id("locus_canvas"))
            .and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok())
        else {
            web_sys::console::error_1(&"locus: canvas #locus_canvas not found".into());
            return;
        };
        let started = eframe::WebRunner::new()
            .start(
                canvas,
                eframe::WebOptions::default(),
                Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
            )
            .await;
        if let Err(e) = started {
            web_sys::console::error_2(&"locus: failed to start".into(), &e);
        }
    });
}
