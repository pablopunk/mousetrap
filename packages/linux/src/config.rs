//! User settings, stored as JSON at `$XDG_CONFIG_HOME/mousetrap/config.json`
//! (`~/.config/mousetrap/config.json`). They mirror the macOS preferences.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum InputMethod {
    /// evdev when the input devices are accessible, otherwise the
    /// compositor keyboard grab.
    #[default]
    Auto,
    /// Always use the compositor keyboard grab (closes other apps' menus).
    Compositor,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// "Mouse travel": free-mouse step in logical pixels (UI: 1…20; movement
    /// clamps it to 4…80 like macOS).
    pub free_mouse_step: f64,
    /// "Global timeout": dismiss the grid and free mouse after this many
    /// seconds without a key (3…60).
    #[serde(alias = "session_timeout_seconds")]
    pub timeout_seconds: f64,
    /// "High contrast pulse" for grid levels 1, 2 and 3.
    pub pulse_grid: [bool; 3],
    /// Show the tray icon. Opening Mousetrap from the app launcher turns it
    /// back on, so the app can never become unreachable.
    pub show_tray_icon: bool,
    pub input_method: InputMethod,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            free_mouse_step: 20.0,
            timeout_seconds: 10.0,
            pulse_grid: [false, false, true],
            show_tray_icon: true,
            input_method: InputMethod::Auto,
        }
    }
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mousetrap")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

impl Settings {
    pub fn load() -> Self {
        let Ok(raw) = std::fs::read_to_string(config_path()) else { return Self::default() };
        match serde_json::from_str::<Settings>(&raw) {
            Ok(settings) => settings.sanitized(),
            Err(e) => {
                eprintln!("mousetrap: ignoring invalid {}: {e}", config_path().display());
                Self::default()
            }
        }
    }

    /// Keep values in the ranges the UI offers.
    pub fn sanitized(mut self) -> Self {
        let finite_or = |v: f64, d: f64| if v.is_finite() { v } else { d };
        self.free_mouse_step = finite_or(self.free_mouse_step, 20.0).clamp(1.0, 20.0).round();
        self.timeout_seconds = finite_or(self.timeout_seconds, 10.0).clamp(3.0, 60.0).round();
        self
    }

    /// Write atomically (temp file + rename) so a crash never leaves a
    /// truncated config behind.
    pub fn save(&self) -> std::io::Result<PathBuf> {
        let path = config_path();
        let dir = config_dir();
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!(".config.json.{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap() + "\n")?;
        std::fs::rename(&tmp, &path)?;
        Ok(path)
    }

    /// Apply one `key=value` change (CLI and settings window).
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let number = || value.trim().parse::<f64>().map_err(|_| format!("{key} must be a number"));
        let boolean = || match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Ok(true),
            "0" | "false" | "off" | "no" => Ok(false),
            _ => Err(format!("{key} must be on or off")),
        };
        match key {
            "free-mouse-step" => self.free_mouse_step = number()?,
            "timeout-seconds" => self.timeout_seconds = number()?,
            "pulse-grid-1" => self.pulse_grid[0] = boolean()?,
            "pulse-grid-2" => self.pulse_grid[1] = boolean()?,
            "pulse-grid-3" => self.pulse_grid[2] = boolean()?,
            "show-tray-icon" => self.show_tray_icon = boolean()?,
            "input-method" => {
                self.input_method = match value.trim() {
                    "auto" => InputMethod::Auto,
                    "compositor" => InputMethod::Compositor,
                    _ => return Err("input-method must be auto or compositor".into()),
                }
            }
            _ => return Err(format!("unknown setting: {key}")),
        }
        *self = self.clone().sanitized();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_macos() {
        let s = Settings::default();
        assert_eq!(s.free_mouse_step, 20.0);
        assert_eq!(s.timeout_seconds, 10.0);
        assert_eq!(s.pulse_grid, [false, false, true]);
        assert!(s.show_tray_icon);
    }

    #[test]
    fn old_configs_still_load() {
        let old = r#"{"session_timeout_seconds": 8.0, "click_backend": "uinput", "free_mouse_step": 5}"#;
        let s: Settings = serde_json::from_str::<Settings>(old).unwrap().sanitized();
        assert_eq!(s.timeout_seconds, 8.0);
        assert_eq!(s.free_mouse_step, 5.0);
        assert_eq!(s.pulse_grid, [false, false, true]);
    }

    #[test]
    fn set_validates_and_clamps() {
        let mut s = Settings::default();
        s.set("timeout-seconds", "500").unwrap();
        assert_eq!(s.timeout_seconds, 60.0);
        s.set("free-mouse-step", "0").unwrap();
        assert_eq!(s.free_mouse_step, 1.0);
        s.set("pulse-grid-1", "on").unwrap();
        assert!(s.pulse_grid[0]);
        assert!(s.set("pulse-grid-1", "maybe").is_err());
        assert!(s.set("free-mouse-step", "NaN").is_ok());
        assert_eq!(s.free_mouse_step, 20.0);
        assert!(s.set("bogus", "1").is_err());
    }
}
