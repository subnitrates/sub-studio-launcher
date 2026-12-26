#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod discord;
mod github;
mod models;
mod ui;
mod updater;

use eframe::egui;

fn build_app_icon() -> egui::IconData {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let idx = (y * size + x) * 4;
            let border = x < 2 || x >= size - 2 || y < 2 || y >= size - 2;
            let diag = (x as i32 - y as i32).abs() <= 2 && x >= 7 && x <= 24;
            let ring = {
                let dx = x as f32 - 15.5;
                let dy = y as f32 - 15.5;
                let d = (dx * dx + dy * dy).sqrt();
                (8.5..=11.5).contains(&d)
            };
            let (r, g, b, a) = if border {
                (56, 189, 248, 255)
            } else if diag {
                (255, 255, 255, 255)
            } else if ring {
                (56, 189, 248, 255)
            } else {
                (15, 23, 42, 255)
            };
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = a;
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

fn main() -> eframe::Result<()> {
    if std::env::args().any(|a| a == "--cleanup-old-exe") {
        updater::cleanup_old_exe_if_present();
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Sub Studio Launcher")
            .with_inner_size([1120.0, 700.0])
            .with_min_inner_size([880.0, 560.0])
            .with_icon(build_app_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "Sub Studio Launcher",
        options,
        Box::new(|cc| Ok(Box::new(ui::SubStudioApp::new(cc)))),
    )
}
