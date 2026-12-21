#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // hide console window on Windows in release

fn config() -> eframe::NativeOptions {
    // Some logging and the likes
    {
        // Silence wgpu log spam (https://github.com/gfx-rs/wgpu/issues/3206)
        let mut rust_log = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_owned());
        for loud_crate in ["naga", "wgpu_core", "wgpu_hal"] {
            if !rust_log.contains(&format!("{loud_crate}=")) {
                rust_log += &format!(",{loud_crate}=warn");
            }
        }
        std::env::set_var("RUST_LOG", rust_log);
    }

    eframe::NativeOptions {
        // NOTE: the old `#[cfg(feature = "wgpu")] renderer: ...Wgpu` line was
        // removed in Phase 1: the `wgpu` feature does not exist in gui's
        // Cargo.toml (it never compiled in, and triggered an unexpected-cfg
        // warning). eframe's default renderer applies.
        hardware_acceleration: eframe::HardwareAcceleration::Preferred,
        ..Default::default()
    }
}

fn main() {
    let options = config();

    env_logger::builder()
        .filter_level(log::LevelFilter::Debug)
        .init();

    if let Err(e) = eframe::run_native("Money Man", options, Box::new(|cc| Ok(gui::start(cc)))) {
        // The GUI never started, so the status bar is unavailable; stderr via
        // the already-initialized env_logger is the only channel.
        log::error!("Money Man failed to start: {e}");
        std::process::exit(1);
    }
}
