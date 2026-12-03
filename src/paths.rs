//! Where the app keeps its files: saved connections, settings and logs.

use std::path::PathBuf;

/// The config directory: `SHOKAI_CONFIG_DIR` when set, otherwise the
/// platform's directory for the app, such as `~/Library/Application
/// Support/dev.shokai.shokai` on macOS or `~/.config/shokai` on Linux.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SHOKAI_CONFIG_DIR") {
        return Some(dir.into());
    }
    directories::ProjectDirs::from("dev", "shokai", "shokai").map(|dirs| dirs.config_dir().into())
}

/// Where logs go: a `logs` directory next to the config.
pub fn log_dir() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("logs"))
}
