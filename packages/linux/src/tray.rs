//! The tray icon (StatusNotifierItem), the Linux counterpart of the macOS
//! menu bar extra: clicking it opens the settings panel, and its menu
//! shows the grid, opens settings, or quits.
//!
//! `ksni` owns the DBus side, including re-registering when the tray host
//! (Waybar, Quickshell, …) restarts. It runs on its own thread; events go to
//! the daemon's main loop through a calloop channel, so the DBus call that
//! triggered them is answered right away.

use calloop::channel::Sender;
use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};

use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    ShowGrid,
    OpenSettings,
    Quit,
}

pub struct Handle(ksni::blocking::Handle<Tray>);

impl Handle {
    /// Remove the icon. Does not wait: the DBus thread finishes on its own.
    pub fn shutdown(self) {
        let _ = self.0.shutdown();
    }
}

pub struct Tray {
    tx: Sender<TrayEvent>,
    icon: Vec<ksni::Icon>,
}

/// The macOS menu bar template icon, tinted with the theme's foreground.
fn icon() -> Vec<ksni::Icon> {
    let bytes: &[u8] = include_bytes!("../assets/TrayIcon.png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let Ok(mut reader) = decoder.read_info() else { return Vec::new() };
    let Some(size) = reader.output_buffer_size() else { return Vec::new() };
    let mut raw = vec![0; size];
    let Ok(info) = reader.next_frame(&mut raw) else { return Vec::new() };
    let channels = info.color_type.samples();
    let tint = theme::foreground();
    let (r, g, b) = ((tint.r * 255.0) as u8, (tint.g * 255.0) as u8, (tint.b * 255.0) as u8);
    let data = raw[..info.buffer_size()]
        .chunks_exact(channels)
        .flat_map(|px| {
            // Template images carry the shape in the alpha channel.
            let alpha = if channels == 2 || channels == 4 { px[channels - 1] } else { 255 };
            [alpha, r, g, b] // ARGB32, network byte order
        })
        .collect();
    vec![ksni::Icon { width: info.width as i32, height: info.height as i32, data }]
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "mousetrap".into()
    }

    fn title(&self) -> String {
        "Mousetrap".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "Mousetrap".into(), description: "Click anywhere with your keyboard".into(), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayEvent::OpenSettings);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Show Grid".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(TrayEvent::ShowGrid);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Settings…".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(TrayEvent::OpenSettings);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit Mousetrap".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(TrayEvent::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        // Keep the service up: the host may be restarting, and ksni
        // re-registers when it is back.
        eprintln!("mousetrap: tray host offline ({reason:?}); waiting for it to come back");
        true
    }
}

/// Show the tray icon. `None` when there is no session bus.
pub fn spawn(tx: Sender<TrayEvent>) -> Option<Handle> {
    let tray = Tray { tx, icon: icon() };
    // Without a StatusNotifierWatcher yet (bar not started) ksni would fail;
    // assume it will appear and let ksni register when it does.
    match tray.assume_sni_available(true).spawn() {
        Ok(handle) => Some(Handle(handle)),
        Err(e) => {
            eprintln!("mousetrap: tray unavailable: {e}");
            None
        }
    }
}

/// The settings window's binary, installed next to `mousetrap`.
fn settings_binary() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("mousetrap-settings")))
        .filter(|path| path.exists())
        .unwrap_or_else(|| "mousetrap-settings".into())
}

/// Open the settings window and wait for it to close. GTK's single-instance
/// application id brings an open window to the front instead.
pub fn run_settings() -> i32 {
    match std::process::Command::new(settings_binary()).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            eprintln!("mousetrap: cannot open settings ({}): {e}", settings_binary().display());
            1
        }
    }
}

/// Open the settings window without blocking the daemon.
pub fn launch_settings() {
    std::thread::spawn(|| {
        let _ = run_settings();
    });
}
