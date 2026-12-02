//! uncmd (uncommander): a keyboard-driven two-panel file manager.
//!
//! Usage: `uncmd [LEFT_DIR] [RIGHT_DIR]`

// No console window for release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod app;
mod find;
mod dirsizes;
mod icons;
mod mnemonic;
mod theme;
mod thumbs;
mod viewer;
mod viewport;
#[cfg(windows)]
mod windrop;
#[cfg(windows)]
mod winshell;
mod panel;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    #[cfg(target_os = "linux")]
    force_x11();

    // Start folders from the command line; otherwise the last session's.
    let args: Vec<PathBuf> = std::env::args_os().skip(1).take(2).map(PathBuf::from).collect();

    // The window / taskbar / Alt+Tab icon (the .exe has the same one embedded).
    let icon = std::sync::Arc::new(
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/uncmd.png")).unwrap_or_default(),
    );
    let _ = viewport::ICON.set(icon.clone());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("uncmd")
            .with_app_id("uncmd")
            .with_icon(icon)
            .with_inner_size([1200.0, 760.0])
            .with_min_inner_size([640.0, 400.0]),
        ..Default::default()
    };
    eframe::run_native(
        "uncmd",
        options,
        Box::new(move |_cc| Ok(Box::new(app::UncmdApp::new(&args)))),
    )
}

/// Dragging files out uses XDND (X11). On Wayland sessions run through
/// XWayland unless UNCMD_NATIVE_WAYLAND is set.
#[cfg(target_os = "linux")]
fn force_x11() {
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var_os("DISPLAY").is_some()
        && std::env::var_os("UNCMD_NATIVE_WAYLAND").is_none()
    {
        std::env::remove_var("WAYLAND_DISPLAY");
    }
}
