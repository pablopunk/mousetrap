# Mousetrap for Linux (Wayland)

Click anywhere with your keyboard, on Hyprland, Sway and other wlroots-style
Wayland compositors. It behaves like the macOS app: the same grid, keys,
timing, settings and tray icon.

<img width="100%" alt="The grid over two windows" src="screenshots/grid.webp" />

Press your shortcut, type the key where you want to click, then refine twice
more. Holding two neighbouring keys targets the edge between them (four keys:
the corner). The labels follow your keyboard layout and the grid takes your
Omarchy theme's accent colour.

| Holding G and H previews the edge between them | The second level |
|---|---|
| <img alt="Two keys held" src="screenshots/chord.webp" /> | <img alt="Second level" src="screenshots/level2.webp" /> |

## Keys

| Key | Grid | Free mouse |
|---|---|---|
| Letters and numbers | Narrow the grid; the third level clicks | — |
| Backspace | Back a level | — |
| Return or Space | Click | Click; twice to double click |
| Shift+Return | Right click | Right click |
| Arrows | Move the mouse freely | Move |
| Shift+arrows | Drag | Drag |
| Escape | Cancel | Cancel |

10 seconds without a key (Global timeout in settings) also cancels, and so
does moving the real mouse, given [input access](#allow-input-access-recommended). While free mouse is on, a ✦ follows the cursor:

<img alt="Free mouse indicator" src="screenshots/free-mouse.webp" />

## Install

```bash
make install-linux          # from the repo root: builds, then runs packaging/install.sh
```

It installs `mousetrap` and `mousetrap-settings` into `~/.local/bin`, a desktop
entry and icon, and the systemd user unit `app-mousetrap.service`, which
starts Mousetrap with your graphical session. Nothing needs root. Building
needs Rust, GTK 4.6+, libadwaita 1.4+ and libxkbcommon.

### Pick a shortcut

Mousetrap doesn't claim any keys; you pick the shortcut in your compositor.
On Hyprland it is a global shortcut:

```lua
-- hyprland.lua (or Omarchy's bindings.lua)
hl.bind("SUPER + SHIFT + SPACE", hl.dsp.global("mousetrap:toggle"), { description = "Toggle Mousetrap" })
```

```ini
# hyprland.conf
bind = SUPER SHIFT, SPACE, global, mousetrap:toggle
```

Elsewhere, bind a key to `mousetrap toggle`. The grid shows your shortcut in
its hint line, and `mousetrap doctor` checks it.

### Allow input access (recommended)

```bash
sudo install -m644 packaging/70-mousetrap.rules /etc/udev/rules.d/
sudo udevadm control --reload && sudo udevadm trigger
```

This is the Linux counterpart of the macOS Accessibility permission. It lets
Mousetrap read keys straight from your keyboards while the grid is up, as the
macOS app's event tap does: open menus in other apps stay open, every key the
grid doesn't use keeps working (your shortcut toggles the grid off again),
and moving the real mouse cancels free mouse.

<img width="100%" alt="An open menu stays open under the grid, and after Escape" src="screenshots/menu-stays-open.webp" />

Without it, Mousetrap still works, by taking the keyboard through the
compositor instead. That closes open menus, as any focused window would.
The rule grants access to the person at the seat (`uaccess`), like being in
the `input` group, which also means programs you run could read your
keyboard.

## Settings and tray

Clicking the tray icon opens settings; its menu shows the grid or quits.
Hiding the tray icon is undone by opening Mousetrap again from your app
launcher (`mousetrap open`).

| | |
|---|---|
| <img alt="Settings" src="screenshots/settings.webp" /> | <img alt="Tray menu" src="screenshots/tray.webp" /> |

## Command line

```text
mousetrap open                 start the daemon if needed, show the tray icon and settings
mousetrap toggle               show or hide the grid
mousetrap activate | cancel
mousetrap key <name> [up]      send a key to the grid: a, shift+return, left, escape…
mousetrap status               the daemon's state as JSON
mousetrap settings set <key> <value>
mousetrap doctor               check this system
mousetrap quit
```

## How it works

| | |
|---|---|
| Grid | A `wlr-layer-shell` overlay on the focused output that never takes focus or the pointer (like the macOS `NSPanel`), drawn in shared memory at the output's fractional scale |
| Pointer | `wlr-virtual-pointer`, bound to the grid's output, so coordinates are exact on every monitor |
| Keys | evdev: keyboards are grabbed while the grid is up; keys the grid doesn't use are passed on through a virtual keyboard. Fallback: an exclusive layer-shell keyboard grab |
| Shortcut | The XDG GlobalShortcuts portal (`mousetrap:toggle`) |
| Tray | StatusNotifierItem via `ksni` |
| Settings | A separate GTK 4 / libadwaita binary, so the resident daemon never loads GTK |

Idle, the daemon sleeps (no timers or wakeups) in about 9 MB of RSS, most of
it its own code. Everything it needs to draw is created when the grid
appears and freed when it goes away.

`src/engine.rs` holds the behaviour as a state machine ported from the macOS
app and is unit tested; `src/daemon.rs` performs its effects on Wayland.

```bash
cargo test
cargo build --release
```
