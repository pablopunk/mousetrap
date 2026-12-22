//! Read-only queries to Hyprland's IPC socket, used when running under
//! Hyprland to match macOS details that Wayland does not expose:
//! where the pointer is, which monitor is focused, which keyboard layout is
//! active and what the user bound the toggle to. Nothing here changes
//! Hyprland's state.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

fn socket() -> Option<PathBuf> {
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    let path = runtime.join("hypr").join(signature).join(".socket.sock");
    path.exists().then_some(path)
}

pub fn available() -> bool {
    socket().is_some()
}

fn query(command: &str) -> Option<Value> {
    let mut stream = UnixStream::connect(socket()?).ok()?;
    stream.set_read_timeout(Some(Duration::from_millis(300))).ok()?;
    stream.set_write_timeout(Some(Duration::from_millis(300))).ok()?;
    stream.write_all(format!("j/{command}").as_bytes()).ok()?;
    let mut out = Vec::new();
    stream.read_to_end(&mut out).ok()?;
    serde_json::from_slice(&out).ok()
}

/// The pointer position in global layout coordinates.
pub fn cursor_position() -> Option<(f64, f64)> {
    let v = query("cursorpos")?;
    Some((v.get("x")?.as_f64()?, v.get("y")?.as_f64()?))
}

/// The name of the focused monitor (e.g. `DP-3`).
pub fn focused_monitor() -> Option<String> {
    query("monitors")?
        .as_array()?
        .iter()
        .find(|m| m.get("focused").and_then(Value::as_bool) == Some(true))
        .and_then(|m| m.get("name")?.as_str().map(str::to_string))
}

/// The active layout index of the main keyboard (its XKB group).
pub fn active_layout_index() -> Option<u32> {
    let devices = query("devices")?;
    let keyboards = devices.get("keyboards")?.as_array()?;
    let main = keyboards
        .iter()
        .find(|k| k.get("main").and_then(Value::as_bool) == Some(true))
        .or_else(|| keyboards.first())?;
    main.get("active_layout_index")?.as_u64().map(|i| i as u32)
}

/// A human-readable form of the user's bind for `mousetrap:toggle`, such as
/// `Super+Shift+Space`, if they made one.
pub fn toggle_bind_label() -> Option<String> {
    let binds = query("binds")?;
    let bind = binds.as_array()?.iter().find(|b| {
        let arg = b.get("arg").and_then(Value::as_str).unwrap_or_default();
        let description = b.get("description").and_then(Value::as_str).unwrap_or_default();
        arg.contains("mousetrap:toggle") || arg.contains("mousetrap toggle") || description.to_lowercase().contains("mousetrap")
    })?;
    let modmask = bind.get("modmask")?.as_u64()?;
    let key = bind.get("key").and_then(Value::as_str).unwrap_or_default();
    let keycode = bind.get("keycode").and_then(Value::as_u64).unwrap_or(0);
    let key = if !key.is_empty() { key_name(key) } else { keycode_name(keycode)? };
    let mut parts = Vec::new();
    for (bit, name) in [(64, "Super"), (4, "Ctrl"), (8, "Alt"), (1, "Shift")] {
        if modmask & bit != 0 {
            parts.push(name.to_string());
        }
    }
    parts.push(key);
    Some(parts.join("+"))
}

fn key_name(key: &str) -> String {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars.flat_map(char::to_lowercase)).collect(),
        None => String::new(),
    }
}

/// Hyprland `code:` binds use XKB key codes (evdev code + 8).
fn keycode_name(code: u64) -> Option<String> {
    let evdev = code.checked_sub(8)? as u16;
    let name = match evdev {
        crate::keys::KEY_SPACE => "Space".to_string(),
        crate::keys::KEY_ENTER => "Return".to_string(),
        crate::keys::KEY_ESC => "Escape".to_string(),
        other => {
            let cell = crate::keys::cell_for_code(other)?;
            crate::keys::FALLBACK_LABELS[cell.row][cell.column].to_uppercase().collect()
        }
    };
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycode_names_use_xkb_codes() {
        assert_eq!(keycode_name(65).as_deref(), Some("Space"));
        assert_eq!(keycode_name(57).as_deref(), Some("N"), "code:57 is the N key");
        assert_eq!(key_name("SPACE"), "Space");
    }
}
