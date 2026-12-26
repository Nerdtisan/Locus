// SPDX-License-Identifier: AGPL-3.0-or-later

//! Desktop + web GUI shell (SPEC §3), on eframe + egui_dock + wgpu (ADR 0001).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod app;
mod chain;
mod constrain;
#[cfg(not(target_arch = "wasm32"))]
mod crash_log;
#[cfg(not(target_arch = "wasm32"))]
mod data_dir;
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
mod library_folder;
mod library_store;
#[cfg(not(target_arch = "wasm32"))]
mod mcp;
mod modify_tool;
#[cfg(not(target_arch = "wasm32"))]
mod os_fonts;
mod oval;
#[cfg(not(target_arch = "wasm32"))]
mod owner;
mod pane_places;
#[cfg(not(target_arch = "wasm32"))]
mod plugin_job;
mod plugin_ui;
#[cfg(not(target_arch = "wasm32"))]
mod plugins;
#[cfg(any(windows, test))]
mod reenter;
mod render;
#[cfg(not(target_arch = "wasm32"))]
mod report;
mod scene;
mod settings;
mod shapes;
mod star;
mod state;
#[cfg(test)]
mod testutil;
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
    // Dev aid (#565): `locus --gpu-check <out-dir> [file.locus]` measures
    // GPU blending off screen and writes `report.txt`, then exits.
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--gpu-check") {
        let out = args.get(i + 1).map_or(".", String::as_str);
        let file = args.get(i + 2).map(std::path::Path::new);
        let code = match views::canvas::gpu_check(std::path::Path::new(out), file) {
            Ok(_) => 0,
            Err(why) => {
                let _ = std::fs::write(std::path::Path::new(out).join("error.txt"), why);
                1
            }
        };
        std::process::exit(code);
    }
    // #667: a data folder of the user's choosing, or none and the OS's.
    let asked = data_dir::requested(std::env::args(), std::env::var_os(data_dir::ENV))
        .and_then(|d| d.map(|d| data_dir::prepare(&d)).transpose());
    match asked {
        Ok(Some(dir)) => data_dir::choose(dir),
        Ok(None) => {}
        Err(why) => {
            // Never fall back to the real folder: say why and stop.
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("Locus")
                .set_description(why)
                .show();
            std::process::exit(2);
        }
    }
    // #724: where a panic happened, in the data folder.
    crash_log::install(data_dir::dir);
    // #925: the Windows error code behind a lost graphics device.
    crash_log::keep_backend_errors();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_title("Locus"),
        // #617: see `render::MSAA_SAMPLES`.
        multisampling: render::MSAA_SAMPLES,
        persistence_path: data_dir::settings_file(),
        ..Default::default()
    };
    let creator: eframe::AppCreator<'static> = Box::new(|cc| {
        let mut app = app::App::new(cc);
        // Dev aid: `locus --stress` opens the 5 000-curve sample.
        if std::env::args().any(|a| a == "--stress") {
            app.load_stress();
        }
        app.open_startup_file(std::env::args());
        app.start_recovery(&cc.egui_ctx);
        Ok(Box::new(app))
    });
    // #855: on Windows, our own event handler around eframe's.
    #[cfg(windows)]
    return reenter::run("locus", options, creator, || {
        crash_log::note(data_dir::dir(), "Locus could not start");
    });
    #[cfg(not(windows))]
    eframe::run_native("locus", options, creator)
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
                Box::new(|cc| {
                    let app = app::App::new(cc);
                    // A hidden copy of the interface for screen readers (#843).
                    locus_web_a11y::install(&cc.egui_ctx, "locus_canvas");
                    Ok(Box::new(app))
                }),
            )
            .await;
        if let Err(e) = started {
            web_sys::console::error_2(&"locus: failed to start".into(), &e);
        }
    });
}
