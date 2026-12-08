#![allow(dead_code)]

mod camera;
mod capture;
mod i18n;
mod image_proc;
mod phase6;
mod phase7;
mod phase8;
mod phase9;
mod plugins;
mod sensor_db;
mod theme;
mod types;
mod ui;

use std::path::PathBuf;
use ui::AstroCapApp;

fn parse_screenshot_arg() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--screenshot" {
            return args.next().map(PathBuf::from);
        }
        if let Some(rest) = arg.strip_prefix("--screenshot=") {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

fn main() -> eframe::Result<()> {
    let screenshot_path = parse_screenshot_arg();
    let is_screenshot = screenshot_path.is_some();

    let mut viewport = egui::ViewportBuilder::default()
        .with_app_id("astrocap")
        .with_title("AstroCap Linux — Planetary & Astrophotography Capture")
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([1024.0, 680.0]);

    if let Some(icon) = theme::load_window_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    if is_screenshot {
        // Open without stealing focus during automated screenshot checks.
        // On Windows also lower behind other windows; on Linux/macOS do not lower so compositors keep drawing.
        viewport = viewport.with_active(false);
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }

    let options = eframe::NativeOptions {
        viewport,
        // Disable VSync in --screenshot mode so Wayland/X11 compositors never stall eglSwapBuffers
        // waiting for wl_surface.frame callbacks while the window is unfocused or behind another app.
        vsync: !is_screenshot,
        ..Default::default()
    };

    eframe::run_native(
        "AstroCap Linux",
        options,
        Box::new(move |cc| {
            let _ = theme::install_cjk_fonts(&cc.egui_ctx);
            if is_screenshot {
                // Keep waking winit's event loop while unfocused so ~120 frames render reliably on Wayland/X11.
                let repaint_ctx = cc.egui_ctx.clone();
                std::thread::Builder::new()
                    .name("astrocap-screenshot-pump".into())
                    .spawn(move || loop {
                        std::thread::sleep(std::time::Duration::from_millis(16));
                        repaint_ctx.request_repaint();
                    })
                    .ok();
            }
            Ok(Box::new(AstroCapApp::new(screenshot_path)))
        }),
    )
}
