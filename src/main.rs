#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod discord;
mod github;
mod models;
mod ui;
mod updater;

use eframe::egui;

fn main() -> eframe::Result<()> {
    if std::env::args().any(|a| a == "--cleanup-old-exe") {
        updater::cleanup_old_exe_if_present();
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Sub Studio Launcher")
            .with_inner_size([1080.0, 680.0])
            .with_min_inner_size([860.0, 540.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Sub Studio Launcher",
        options,
        Box::new(|cc| Ok(Box::new(ui::SubStudioApp::new(cc)))),
    )
}
