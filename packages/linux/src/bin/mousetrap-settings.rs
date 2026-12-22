//! The settings window (GTK 4 + libadwaita), the counterpart of the macOS
//! menu bar panel: the same settings, in the same order, with the same
//! wording. Changes are saved at once and the running daemon reloads them.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;

use mousetrap::config::Settings;
use mousetrap::ipc::{self, Request};
use mousetrap::{VERSION, evdev, hyprland};

const APP_ID: &str = "com.pablopunk.mousetrap.Settings";
const UNIT: &str = "app-mousetrap.service";

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_window);
    // The CLI already consumed `settings`; don't let GApplication treat
    // our arguments as files to open.
    let _ = app.run_with_args(&["mousetrap"]);
    0
}

type Shared = Rc<RefCell<Settings>>;

/// Save and tell the daemon. Fine if it is not running.
fn commit(settings: &Shared) {
    let s = settings.borrow().clone().sanitized();
    if let Err(e) = s.save() {
        eprintln!("mousetrap: cannot save settings: {e}");
    }
    let _ = ipc::send(&Request::Reload);
}

fn launch_at_login_enabled() -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "is-enabled", "--quiet", UNIT])
        .status()
        .is_ok_and(|s| s.success())
}

fn set_launch_at_login(on: bool) -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", if on { "enable" } else { "disable" }, UNIT])
        .status()
        .is_ok_and(|s| s.success())
}

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::builder().label(text).xalign(0.0).wrap(true).build();
    label.add_css_class("dim-label");
    label.add_css_class("caption");
    label
}

fn build_window(app: &adw::Application) {
    if let Some(window) = app.active_window() {
        window.present();
        return;
    }
    let settings: Shared = Rc::new(RefCell::new(Settings::load()));

    let window = adw::PreferencesWindow::builder()
        .application(app)
        .default_width(460)
        .default_height(680)
        // A fixed-size panel like the macOS one; tiling compositors float
        // windows that cannot be resized.
        .resizable(false)
        .title("Mousetrap")
        .icon_name("mousetrap")
        .search_enabled(false)
        .build();

    // -- Settings ------------------------------------------------------------
    let page = adw::PreferencesPage::builder().title("Settings").icon_name("emblem-system-symbolic").build();

    let access = evdev::probe();
    if !access.can_grab() {
        let group = adw::PreferencesGroup::new();
        let banner = adw::ActionRow::builder()
            .title("Input access needed")
            .subtitle(
                "Without access to your keyboards, Mousetrap grabs the keyboard through the compositor, \
                 which closes open menus in other apps. Install the udev rule from the README \
                 (packaging/70-mousetrap.rules) and log in again.",
            )
            .build();
        banner.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        group.add(&banner);
        page.add(&group);
    }

    let preferences = adw::PreferencesGroup::builder().title("Preferences").build();
    let login = adw::SwitchRow::builder()
        .title("Launch at login")
        .subtitle("Start Mousetrap automatically")
        .active(launch_at_login_enabled())
        .build();
    login.connect_active_notify(|row| {
        if !set_launch_at_login(row.is_active()) {
            // Show the real state when systemd refused.
            row.set_active(launch_at_login_enabled());
        }
    });
    preferences.add(&login);
    let tray = adw::SwitchRow::builder()
        .title("Show tray icon")
        .subtitle("Reopen app to re-enable")
        .active(settings.borrow().show_tray_icon)
        .build();
    {
        let settings = settings.clone();
        tray.connect_active_notify(move |row| {
            settings.borrow_mut().show_tray_icon = row.is_active();
            commit(&settings);
        });
    }
    preferences.add(&tray);
    page.add(&preferences);

    let behaviour = adw::PreferencesGroup::new();

    let shortcut = adw::ActionRow::builder().title("Activate").build();
    shortcut.add_prefix(&gtk::Image::from_icon_name("input-keyboard-symbolic"));
    match hyprland::available().then(hyprland::toggle_bind_label).flatten() {
        Some(label) => {
            let key = gtk::Label::new(Some(&label));
            key.add_css_class("monospace");
            shortcut.add_suffix(&key);
            shortcut.set_subtitle("Set in your Hyprland config");
        }
        None => shortcut.set_subtitle(
            "Bind a key in your compositor. Hyprland: hl.bind(\"SUPER + SHIFT + SPACE\", \
             hl.dsp.global(\"mousetrap:toggle\"), { description = \"Toggle Mousetrap\" }). Others: run `mousetrap toggle`.",
        ),
    }
    shortcut.set_subtitle_selectable(true);
    behaviour.add(&shortcut);

    let timeout = adw::SpinRow::builder()
        .title("Global timeout")
        .subtitle("Dismiss the UI when no action is taken (seconds)")
        .adjustment(&gtk::Adjustment::new(settings.borrow().timeout_seconds, 3.0, 60.0, 1.0, 5.0, 0.0))
        .digits(0)
        .numeric(true)
        .snap_to_ticks(true)
        .build();
    timeout.add_prefix(&gtk::Image::from_icon_name("alarm-symbolic"));
    {
        let settings = settings.clone();
        timeout.connect_value_notify(move |row| {
            settings.borrow_mut().timeout_seconds = row.value();
            commit(&settings);
        });
    }
    behaviour.add(&timeout);

    let travel = adw::ActionRow::builder().title("Mouse travel").build();
    travel.add_prefix(&gtk::Image::from_icon_name("input-mouse-symbolic"));
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 1.0, 20.0, 1.0);
    scale.set_value(settings.borrow().free_mouse_step);
    scale.set_digits(0);
    scale.set_draw_value(true);
    scale.set_value_pos(gtk::PositionType::Right);
    scale.set_width_request(150);
    scale.set_valign(gtk::Align::Center);
    {
        let settings = settings.clone();
        scale.connect_value_changed(move |scale| {
            let value = scale.value().round();
            if (settings.borrow().free_mouse_step - value).abs() >= 0.5 {
                settings.borrow_mut().free_mouse_step = value;
                commit(&settings);
            }
        });
    }
    travel.add_suffix(&scale);
    travel.set_subtitle("Return to click (twice to double click) · Shift+Return to right click · Shift+arrows to drag");
    behaviour.add(&travel);

    let pulse = adw::ActionRow::builder()
        .title("High contrast pulse")
        .subtitle("Fade in/out the grid to reveal content behind it")
        .build();
    pulse.add_prefix(&gtk::Image::from_icon_name("display-brightness-symbolic"));
    let pills = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    pills.add_css_class("linked");
    pills.set_valign(gtk::Align::Center);
    for (level, label) in ["1st", "2nd", "3rd"].into_iter().enumerate() {
        let button = gtk::ToggleButton::with_label(label);
        button.set_active(settings.borrow().pulse_grid[level]);
        let settings = settings.clone();
        button.connect_toggled(move |b| {
            settings.borrow_mut().pulse_grid[level] = b.is_active();
            commit(&settings);
        });
        pills.append(&button);
    }
    pulse.add_suffix(&pills);
    behaviour.add(&pulse);
    page.add(&behaviour);

    let keys = adw::PreferencesGroup::builder().title("Keys").build();
    for (title, subtitle) in [
        ("Letters", "Narrow the grid; press two neighbours together to pick the edge between them"),
        ("Backspace", "Go back a level"),
        ("Return or Space", "Click; twice to double click"),
        ("Shift+Return", "Right click"),
        ("Arrows", "Move the mouse freely; Shift+arrows drag"),
        ("Escape", "Cancel"),
    ] {
        keys.add(&adw::ActionRow::builder().title(title).subtitle(subtitle).build());
    }
    page.add(&keys);

    let quit_group = adw::PreferencesGroup::new();
    let quit = gtk::Button::with_label("Quit Mousetrap");
    quit.add_css_class("destructive-action");
    quit.add_css_class("pill");
    quit.set_halign(gtk::Align::Center);
    {
        let window = window.clone();
        quit.connect_clicked(move |_| {
            let _ = ipc::send(&Request::Quit);
            window.close();
        });
    }
    quit_group.add(&quit);
    page.add(&quit_group);

    // -- About ---------------------------------------------------------------
    let about_page = adw::PreferencesPage::builder().title("About").icon_name("help-about-symbolic").build();
    let about = adw::PreferencesGroup::builder()
        .title(format!("Mousetrap v{VERSION}"))
        .description("Made with 🩵 by Pablo Varela")
        .build();
    for (title, url) in [("GitHub", "https://github.com/pablopunk/mousetrap"), ("pablopunk.com", "https://pablopunk.com")] {
        let row = adw::ActionRow::builder().title(title).subtitle(url).activatable(true).build();
        row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
        let url = url.to_string();
        row.connect_activated(move |_| {
            let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
        });
        about.add(&row);
    }
    let config = adw::ActionRow::builder()
        .title("Settings file")
        .subtitle(mousetrap::config::config_path().display().to_string())
        .subtitle_selectable(true)
        .build();
    about.add(&config);
    about_page.add(&about);
    let status = adw::PreferencesGroup::builder().title("Status").build();
    let input = if access.can_grab() {
        format!("Keyboard interception through evdev ({} keyboards)", access.keyboards)
    } else {
        "Compositor keyboard grab (no input device access)".into()
    };
    status.add(&adw::ActionRow::builder().title("Input").subtitle(input).build());
    let daemon = if ipc::send(&Request::Ping).is_ok() { "Running" } else { "Not running — start it with `mousetrap open`" };
    status.add(&adw::ActionRow::builder().title("Daemon").subtitle(daemon).build());
    status.add(&caption("Mousetrap updates come from your package manager."));
    about_page.add(&status);

    window.add(&page);
    window.add(&about_page);
    window.present();
}
