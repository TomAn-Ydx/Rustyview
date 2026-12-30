//! User preferences that survive between launches (theme, info panel).
//!
//! Stored as pretty-printed JSON in `$XDG_CONFIG_HOME/rustyview/settings.json`
//! (falling back to `~/.config/rustyview/settings.json`). The
//! `RUSTYVIEW_CONFIG_DIR` environment variable overrides the directory, which
//! keeps tests away from the real config.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Everything the viewer remembers between launches.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Dark theme is the default.
    pub dark: bool,
    /// The card-style info panel starts closed.
    pub show_info: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dark: true,
            show_info: false,
        }
    }
}

impl Settings {
    /// Directory holding config files (respecting `RUSTYVIEW_CONFIG_DIR`).
    pub fn config_dir() -> PathBuf {
        if let Ok(dir) = std::env::var("RUSTYVIEW_CONFIG_DIR") {
            if !dir.is_empty() {
                return PathBuf::from(dir);
            }
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| Path::new(&home).join(".config"))
            })
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("rustyview")
    }

    pub fn path() -> PathBuf {
        Self::config_dir().join("settings.json")
    }

    /// Load settings; missing or unreadable files yield the defaults.
    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Persist settings, creating the directory if needed. Failures are
    /// logged, never fatal — a broken config file must not stop the viewer.
    pub fn save(&self) {
        let path = Self::path();
        if let Err(err) = self.save_to(&path) {
            log::warn!("could not save settings to {}: {err}", path.display());
        }
    }

    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_fallbacks() {
        let dir = std::env::temp_dir().join(format!("rustyview-settings-{}", std::process::id()));
        let path = dir.join("nested/settings.json");

        // Missing file yields defaults.
        assert_eq!(Settings::load_from(&path), Settings::default());

        // Round trip, including directory creation.
        let settings = Settings {
            dark: false,
            show_info: true,
        };
        settings.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), settings);

        // Missing fields fall back to their defaults.
        std::fs::write(&path, r#"{ "show_info": true }"#).unwrap();
        let loaded = Settings::load_from(&path);
        assert!(loaded.show_info);
        assert!(loaded.dark);

        // Garbage yields defaults instead of an error.
        std::fs::write(&path, "not json at all").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());

        std::fs::remove_dir_all(&dir).ok();
    }
}