//! The accent colour, the Linux counterpart of `NSColor.controlAccentColor`.
//!
//! Read fresh on every activation so a theme switch shows up immediately:
//! 1. the Omarchy theme's `accent`, when Omarchy is installed;
//! 2. the desktop's accent colour from the XDG settings portal;
//! 3. macOS's default blue.

use std::path::PathBuf;
use std::time::Duration;

use crate::render::Color;

pub const DEFAULT_ACCENT: Color = Color::rgb(10.0 / 255.0, 132.0 / 255.0, 1.0);

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Parse `<key> = "#rrggbb"` from an Omarchy `colors.toml`. Theme files
/// write the value quoted, bare, or followed by a comment.
pub fn parse_omarchy_color(toml: &str, wanted: &str) -> Option<Color> {
    toml.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        if key.trim() != wanted {
            return None;
        }
        let value = value.split('#').find(|s| !s.trim().is_empty() && !s.contains('"'))
            .map(|s| format!("#{}", s.trim()));
        let quoted = line.split('"').nth(1).map(str::to_string);
        quoted.or(value).and_then(|v| Color::from_hex(&v))
    })
}

fn omarchy_color(key: &str) -> Option<Color> {
    let home = home()?;
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"));
    [
        state.join("omarchy/current/theme/colors.toml"),
        home.join(".config/omarchy/current/theme/colors.toml"),
    ]
    .iter()
    .find_map(|p| std::fs::read_to_string(p).ok().and_then(|t| parse_omarchy_color(&t, key)))
}

/// The colour for monochrome icons (the tray icon): the Omarchy theme's
/// foreground, or white, which suits the usual dark bars.
pub fn foreground() -> Color {
    omarchy_color("foreground").unwrap_or(Color::WHITE)
}

fn portal_accent() -> Option<Color> {
    use zbus::blocking::{Connection, Proxy};
    let conn = Connection::session().ok()?;
    let proxy = Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    )
    .ok()?;
    let reply: zbus::zvariant::OwnedValue =
        proxy.call("ReadOne", &("org.freedesktop.appearance", "accent-color")).ok()?;
    let (r, g, b): (f64, f64, f64) = reply.try_into().ok()?;
    let valid = |v: f64| (0.0..=1.0).contains(&v);
    (valid(r) && valid(g) && valid(b)).then(|| Color::rgb(r as f32, g as f32, b as f32))
}

/// The accent colour, resolved within a short time budget.
pub fn accent() -> Color {
    if let Some(c) = omarchy_color("accent") {
        return c;
    }
    // The portal can be slow or missing; never let it delay the grid.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(portal_accent());
    });
    rx.recv_timeout(Duration::from_millis(150)).ok().flatten().unwrap_or(DEFAULT_ACCENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omarchy_accent_formats() {
        let expected = Color::from_hex("#26BBD9");
        assert_eq!(parse_omarchy_color("foreground = \"#fff\"\naccent = \"#26BBD9\"\n", "accent"), expected);
        assert_eq!(parse_omarchy_color("accent=\"#26bbd9\" # cyan", "accent"), expected);
        assert_eq!(parse_omarchy_color("accent = #26BBD9", "accent"), expected);
        assert_eq!(parse_omarchy_color("accent_dim = \"#000000\"", "accent"), None);
    }
}
