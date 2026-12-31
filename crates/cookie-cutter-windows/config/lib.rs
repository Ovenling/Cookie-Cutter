//! Configuration access for the CLI, daemon and GUI.
#![cfg(windows)]

#[path = "../../cookie-cutter-daemon/src/config.rs"]
pub mod config;
pub fn config_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("APPDATA").expect("missing APPDATA"))
        .join("ing.ovenl.cookie_cutter")
        .join("config.toml")
}

pub fn load_config() -> std::result::Result<cookie_cutter_core::Config, String> {
    config::ConfigLoader::from_files(vec![], Some(config_path()))
        .load()
        .map(|v| v.config)
        .map_err(|e| e.to_string())
}
