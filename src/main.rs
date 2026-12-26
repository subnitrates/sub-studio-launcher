#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod discord;
mod github;
mod models;
mod ui;
mod updater;

use eframe::egui;

fn build_submarine_icon() -> egui::IconData {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let idx = (y * size + x) * 4;
            let xf = x as f32;
            let yf = y as f32;
            let border = x < 2 || x >= size - 2 || y < 2 || y >= size - 2;
            // Submarine hull: rounded capsule from x=7..25, y=15..22
            let in_hull = (10.0..=22.0).contains(&xf) && (15.0..=21.5).contains(&yf)
                || ((xf - 10.0).hypot(yf - 18.25) <= 3.25)
                || ((xf - 22.0).hypot(yf - 18.25) <= 3.25);
            // Conning tower
            let in_tower = (13.0..=18.5).contains(&xf) && (11.5..=15.5).contains(&yf);
            // Periscope
            let in_scope = ((15.0..=16.5).contains(&xf) && (8.0..=12.0).contains(&yf))
                || ((15.0..=19.0).contains(&xf) && (8.0..=9.5).contains(&yf));
            // Tail fin
            let in_tail = (4.5..=7.5).contains(&xf) && (16.0..=20.5).contains(&yf);
            // Portholes
            let in_port = (xf - 13.0).hypot(yf - 18.2) <= 1.2
                || (xf - 17.0).hypot(yf - 18.2) <= 1.2
                || (xf - 21.0).hypot(yf - 18.2) <= 1.2;

            let (r, g, b, a) = if border {
                (56, 189, 248, 255)
            } else if in_port {
                (15, 23, 42, 255)
            } else if in_hull {
                (248, 250, 252, 255)
            } else if in_tower || in_scope || in_tail {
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
            .with_icon(build_submarine_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "Sub Studio Launcher",
        options,
        Box::new(|cc| Ok(Box::new(ui::SubStudioApp::new(cc)))),
    )
}
