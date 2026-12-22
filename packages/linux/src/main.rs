//! Mousetrap for Linux (Wayland): click anywhere with your keyboard.
//!
//! The daemon lives in the tray. Bind a key in your compositor to
//! `mousetrap toggle` (or, on Hyprland, to the `mousetrap:toggle` global
//! shortcut) to show the grid.

use mousetrap::{config, daemon, doctor, ipc, tray};

use ipc::Request;

/// Run the settings window, a separate binary so the daemon stays small.
fn settings_window() -> i32 {
    tray::run_settings()
}

const USAGE: &str = "\
usage: mousetrap <command>

  open                  start the daemon if needed, show the tray icon and settings
  toggle                show or hide the grid (bind this to a key)
  activate              show the grid
  cancel                hide the grid and leave free-mouse mode
  key <name> [up]       send a key to the grid (a, shift+return, left, escape, …)
  status                print the daemon's state as JSON
  settings              open the settings window
  settings set <key> <value>
                        change a setting (free-mouse-step, timeout-seconds,
                        pulse-grid-1/2/3, show-tray-icon, input-method)
  doctor                check that this system can run Mousetrap
  init-config           write the default settings file if there is none
  print-config          print the settings as JSON
  quit                  stop the daemon
  daemon                run the daemon in the foreground";

fn send(request: Request) -> i32 {
    match ipc::send(&request) {
        Ok(response) => {
            if !response.message.is_empty() && (!response.ok || matches!(request, Request::Status)) {
                if response.ok {
                    println!("{}", response.message);
                } else {
                    eprintln!("mousetrap: {}", response.message);
                }
            }
            response.exit_code
        }
        Err(e) => {
            eprintln!("mousetrap: the daemon is not running ({e}); start it with `mousetrap open`");
            1
        }
    }
}

/// Start the daemon in the background, preferring the systemd user unit so
/// it is supervised like any other session service.
fn start_daemon() -> bool {
    if ipc::send(&Request::Ping).is_ok() {
        return true;
    }
    let via_systemd = std::process::Command::new("systemctl")
        .args(["--user", "start", "app-mousetrap.service"])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !via_systemd {
        let exe = std::env::current_exe().unwrap_or_else(|_| "mousetrap".into());
        if let Err(e) = std::process::Command::new(exe)
            .arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
        {
            eprintln!("mousetrap: cannot start the daemon: {e}");
            return false;
        }
    }
    for _ in 0..40 {
        if ipc::send(&Request::Ping).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    eprintln!("mousetrap: the daemon did not start; run `mousetrap daemon` to see why");
    false
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let code = match arg(0) {
        Some("toggle") => send(Request::Toggle),
        Some("activate") => send(Request::Activate),
        Some("cancel") => send(Request::Cancel),
        Some("key") => match arg(1) {
            Some(key) => send(Request::Key { key: key.into(), pressed: arg(2) != Some("up") }),
            None => {
                eprintln!("{USAGE}");
                2
            }
        },
        Some("status") => send(Request::Status),
        Some("quit") => send(Request::Quit),
        Some("open") => {
            // Reopening the app must always bring the tray icon back.
            if start_daemon() {
                send(Request::ShowTray);
                settings_window()
            } else {
                1
            }
        }
        Some("settings") if args.len() == 1 => settings_window(),
        Some("settings") if arg(1) == Some("set") && args.len() == 4 => {
            let mut settings = config::Settings::load();
            match settings.set(&args[2], &args[3]).and_then(|()| settings.save().map_err(|e| e.to_string())) {
                Ok(_) => {
                    // Apply to a running daemon; fine if there is none.
                    let _ = ipc::send(&Request::Reload);
                    0
                }
                Err(e) => {
                    eprintln!("mousetrap: {e}");
                    1
                }
            }
        }
        Some("doctor") => doctor::run(),
        Some("init-config") => {
            let path = config::config_path();
            if path.exists() {
                println!("{} already exists", path.display());
                0
            } else {
                match config::Settings::default().save() {
                    Ok(path) => {
                        println!("{}", path.display());
                        0
                    }
                    Err(e) => {
                        eprintln!("mousetrap: {e}");
                        1
                    }
                }
            }
        }
        Some("print-config") => {
            println!("{}", serde_json::to_string_pretty(&config::Settings::load()).unwrap());
            0
        }
        Some("daemon") => daemon::run(),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            0
        }
        Some("-V" | "--version") => {
            println!("mousetrap {}", mousetrap::VERSION);
            0
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    };
    std::process::exit(code);
}
