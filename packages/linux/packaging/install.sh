#!/bin/bash
# Install Mousetrap for the current user (no root needed):
#   ~/.local/bin/mousetrap, the desktop entry and icon, and the systemd user
#   unit (enabled, so Mousetrap starts with your graphical session).
# The udev rule for input access needs root and is printed, not installed.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"
bin="$root/target/release/mousetrap"
[ -x "$bin" ] || { echo "build first: cargo build --release --manifest-path $root/Cargo.toml" >&2; exit 1; }

data="${XDG_DATA_HOME:-$HOME/.local/share}"
config="${XDG_CONFIG_HOME:-$HOME/.config}"
install -Dm755 "$bin" "$HOME/.local/bin/mousetrap"
install -Dm755 "$bin-settings" "$HOME/.local/bin/mousetrap-settings"
# An absolute Exec: the desktop portal looks this entry up to know who
# Mousetrap is (for the global shortcut), and rejects it when the binary is
# not on its own PATH, which rarely includes ~/.local/bin.
install -d "$data/applications"
sed "s|^Exec=mousetrap |Exec=$HOME/.local/bin/mousetrap |" "$here/mousetrap.desktop" > "$data/applications/mousetrap.desktop"
install -Dm644 "$root/assets/AppIcon.png" "$data/icons/hicolor/256x256/apps/mousetrap.png"
install -Dm644 "$here/app-mousetrap.service" "$config/systemd/user/app-mousetrap.service"

if command -v systemctl >/dev/null && systemctl --user show-environment >/dev/null 2>&1; then
    systemctl --user daemon-reload
    systemctl --user enable app-mousetrap.service
    systemctl --user restart app-mousetrap.service || true
fi

echo "Installed. Bind a key to show the grid, for example in Hyprland:"
echo "    hl.bind(\"SUPER + SHIFT + SPACE\", hl.dsp.global(\"mousetrap:toggle\"), { description = \"Toggle Mousetrap\" })   (Lua config)"
echo "    bind = SUPER SHIFT, SPACE, global, mousetrap:toggle                          (hyprland.conf)"
echo "Other compositors: bind a key to \`mousetrap toggle\`."
if ! "$HOME/.local/bin/mousetrap" doctor | grep -q '^\[ok\] keyboard-access'; then
    echo
    echo "For the best experience (menus stay open, shortcuts keep working), allow input access:"
    echo "    sudo install -m644 $here/70-mousetrap.rules /etc/udev/rules.d/"
    echo "    sudo udevadm control --reload && sudo udevadm trigger"
fi
