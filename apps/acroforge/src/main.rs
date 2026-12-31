#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! AcroForge Native Desktop Entry Point (Pure Rust + Slint — Zero WebView / Electron)
//! Tervixa Forge (Tervixa.corp) · https://forge.tervixa.in

fn main() {
    let initial_file = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    if let Err(err) = acroforge_ui::run(initial_file) {
        if let Some(dir) = dirs::config_dir() {
            let log_dir = dir.join("TervixaForge").join("AcroForge");
            let _ = std::fs::create_dir_all(&log_dir);
            let _ = std::fs::write(log_dir.join("error.log"), format!("{err:#}\n"));
        }
        std::process::exit(1);
    }
}
