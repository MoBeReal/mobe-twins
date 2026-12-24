// Hide the console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! `mobe-twins.exe` opens the window; `mobe-twins.exe "C:\Some\Folder"` also scans that folder.
//! Explorer's right-click menu uses the second form.
//!
//! Closing the window hides it to the system tray (Windows). Only one copy runs: a second
//! launch brings back the window of the first one.

use eframe::egui;
use mobe_twins::{APP_NAME, ICON_PNG, app, decode_png, single_instance, system};

fn main() -> eframe::Result {
    let folder = std::env::args_os().nth(1).map(system::folder_argument);
    // A full path, because the copy already running may have another current folder.
    let folder = folder.map(|f| std::path::absolute(&f).unwrap_or(f));
    let listener = match single_instance::start(folder.as_deref()) {
        single_instance::Start::Handed => return Ok(()),
        single_instance::Start::First(listener) => listener,
    };
    let (rgba, width, height) = decode_png(ICON_PNG);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_inner_size([1180.0, 740.0])
            .with_min_inner_size([940.0, 600.0])
            .with_icon(egui::IconData { rgba, width, height }),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(APP_NAME, options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, folder, listener)))))
}
