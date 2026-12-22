//! Mousetrap for Linux (Wayland): click anywhere with your keyboard.
//!
//! The library holds everything but the settings window, so the resident
//! daemon never loads GTK; `mousetrap-settings` is its own binary.

pub mod config;
pub mod daemon;
pub mod doctor;
pub mod engine;
pub mod evdev;
pub mod grid;
pub mod hyprland;
pub mod ipc;
pub mod keys;
pub mod render;
pub mod shortcuts;
pub mod theme;
pub mod tray;

/// The product version, shared with the macOS app (`VERSION`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Exits after a short delay, for failsafes that run while the tray thread
/// may be answering a DBus call: killing it mid-reply hangs some tray hosts
/// (AGENTS.md), and 400 ms is enough for in-flight replies to go out.
pub fn exit_after_replies(code: i32) -> ! {
    std::thread::sleep(std::time::Duration::from_millis(400));
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    #[test]
    fn cargo_version_matches_product_version() {
        assert_eq!(super::VERSION, include_str!("../../../VERSION").trim());
    }
}
