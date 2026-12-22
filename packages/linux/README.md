# Mousetrap for Linux

<img width="100%" alt="The Mousetrap grid on Hyprland" src="screenshots/grid.webp" />

## Install

Wayland (Hyprland, Sway and other wlroots-style compositors):

```bash
curl -fsSL https://raw.githubusercontent.com/pablopunk/mousetrap/main/install.sh | bash
```

It asks before setting up input access (sudo) and a Hyprland shortcut. Run it again to update; add `-s -- --uninstall` after `bash` to remove Mousetrap.

From a checkout: `make install-linux`.
