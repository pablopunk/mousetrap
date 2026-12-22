//! `mousetrap doctor`: check that this system can run Mousetrap, and say
//! how to fix what is missing.

use crate::{config, evdev, hyprland, ipc};

pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    /// Whether Mousetrap works without it (with less).
    pub optional: bool,
    pub detail: String,
}

fn wayland_display() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|dir| {
            std::fs::read_dir(dir).is_ok_and(|mut entries| {
                entries.any(|e| e.is_ok_and(|e| e.file_name().to_string_lossy().starts_with("wayland-")))
            })
        })
}

pub fn run_checks() -> Vec<Check> {
    let access = evdev::probe();
    let mut checks = vec![Check {
        name: "wayland",
        ok: wayland_display(),
        optional: false,
        detail: "a Wayland session (Hyprland, Sway, or another wlroots-style compositor)".into(),
    }];
    checks.push(Check {
        name: "keyboard-access",
        ok: access.can_grab(),
        optional: true,
        detail: if access.can_grab() {
            format!("{} keyboard(s) and /dev/uinput: keys are intercepted without stealing focus", access.keyboards)
        } else {
            "no access to keyboards or /dev/uinput: Mousetrap falls back to a keyboard grab that closes \
             open menus in other apps. Install packaging/70-mousetrap.rules (see the README) and log in again"
                .into()
        },
    });
    checks.push(Check {
        name: "mouse-access",
        ok: access.pointers > 0,
        optional: true,
        detail: "reading mice and touchpads, so moving the real mouse ends free-mouse mode".into(),
    });
    checks.push(Check {
        name: "daemon",
        ok: ipc::send(&ipc::Request::Ping).is_ok(),
        optional: true,
        detail: "the tray daemon is running (`mousetrap open` starts it)".into(),
    });
    if hyprland::available() {
        let bind = hyprland::toggle_bind_label();
        checks.push(Check {
            name: "hyprland-shortcut",
            ok: bind.is_some(),
            optional: true,
            detail: match bind {
                Some(label) => format!("{label} toggles the grid"),
                None => "no key bound yet; add to your Hyprland config, for example:\n    \
                         bind = SUPER SHIFT, SPACE, global, mousetrap:toggle    (hyprland.conf)\n    \
                         hl.bind(\"SUPER + SHIFT + SPACE\", hl.dsp.global(\"mousetrap:toggle\"), { description = \"Toggle Mousetrap\" })    (Lua)"
                    .into(),
            },
        });
    }
    checks.push(Check {
        name: "config",
        ok: config::config_path().exists(),
        optional: true,
        detail: format!("{} (defaults are used without it)", config::config_path().display()),
    });
    checks
}

pub fn run() -> i32 {
    let mut failures = 0;
    for check in run_checks() {
        let status = match (check.ok, check.optional) {
            (true, _) => "ok",
            (false, true) => "warn",
            (false, false) => "FAIL",
        };
        println!("[{status}] {}: {}", check.name, check.detail);
        if !check.ok && !check.optional {
            failures += 1;
        }
    }
    i32::from(failures > 0)
}
