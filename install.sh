#!/usr/bin/env bash
# Install Mousetrap on Linux (Wayland):
#
#   curl -fsSL https://raw.githubusercontent.com/pablopunk/mousetrap/main/install.sh | bash
#
# It installs Mousetrap for your user (~/.local), starts it with your
# session, then asks before each system change: input access (a udev rule,
# with sudo) and, on Hyprland, a shortcut to show the grid. Run it again to
# update. Uninstall with:
#
#   curl -fsSL https://raw.githubusercontent.com/pablopunk/mousetrap/main/install.sh | bash -s -- --uninstall
#
# Environment: MOUSETRAP_VERSION=v0.7.0 installs that release instead of the
# latest. Run from a checkout with a release build
# (packages/linux/target/release/mousetrap), it installs that build.
set -euo pipefail

repo="pablopunk/mousetrap"
bin_dir="$HOME/.local/bin"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
config="${XDG_CONFIG_HOME:-$HOME/.config}"
unit="app-mousetrap.service"
rules="/etc/udev/rules.d/70-mousetrap.rules"
modules="/etc/modules-load.d/mousetrap.conf"
# Marks the lines the installer adds to a Hyprland config, so it can find
# them again (to skip, update or remove them) and never touches anything else.
begin_mark="mousetrap: added by Mousetrap's installer"
end_mark="mousetrap: end"

say() { printf '\033[1m%s\033[0m\n' "$*"; }
warn() { printf '\033[33m%s\033[0m\n' "$*" >&2; }
die() { printf '\033[31m%s\033[0m\n' "$*" >&2; exit 1; }

# The script usually arrives on stdin (curl | bash), so questions read the
# terminal directly. Without one, every question takes its default answer
# from $MOUSETRAP_YES (unset: skip).
ask() {
    local prompt="$1" default="$2" answer
    if [ -r /dev/tty ] && [ -w /dev/tty ] && { : </dev/tty; } 2>/dev/null; then
        printf '%s ' "$prompt" >/dev/tty
        IFS= read -r answer </dev/tty || answer=""
    else
        answer="${MOUSETRAP_YES:+$default}"
        [ -n "$answer" ] || answer="n"
    fi
    printf '%s' "${answer:-$default}"
}
confirm() { case "$(ask "$1 [Y/n]" y)" in [nN]*) return 1 ;; *) return 0 ;; esac; }

doctor_ok() { "$bin_dir/mousetrap" doctor 2>/dev/null | grep -q "^\[ok\] $1:"; }

hypr_running() {
    [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] || ls "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"/hypr/*/.socket.sock >/dev/null 2>&1
}

# The config file a Hyprland bind goes in: Omarchy's personal bindings, else
# the main Lua config, else the classic one.
hypr_config() {
    local dir="$config/hypr"
    for file in "$dir/bindings.lua" "$dir/hyprland.lua" "$dir/hyprland.conf"; do
        [ -f "$file" ] && { printf '%s' "$file"; return; }
    done
}

# Removes the installer's block (and only it) from a Hyprland config.
strip_block() {
    local file="$1"
    [ -f "$file" ] && grep -qF "$begin_mark" "$file" || return 1
    sed -i "/$begin_mark/,/$end_mark/d" "$file"
}

# Reloads Hyprland; on a new config error, puts the backup back.
hypr_apply() {
    local file="$1" backup="$2" before after
    before="$(hyprctl configerrors 2>/dev/null || true)"
    hyprctl reload >/dev/null 2>&1 || true
    sleep 0.5
    after="$(hyprctl configerrors 2>/dev/null || true)"
    if [ "$after" != "$before" ] && [ -n "$(printf '%s' "$after" | tr -d '[:space:]')" ]; then
        cp "$backup" "$file"
        hyprctl reload >/dev/null 2>&1 || true
        warn "Hyprland rejected the shortcut, so $file is back as it was:"
        warn "$after"
        return 1
    fi
}

uninstall() {
    say "Removing Mousetrap"
    if systemctl --user show-environment >/dev/null 2>&1; then
        systemctl --user disable --now "$unit" 2>/dev/null || true
    fi
    "$bin_dir/mousetrap" quit >/dev/null 2>&1 || true
    rm -f "$bin_dir/mousetrap" "$bin_dir/mousetrap-settings" \
        "$data/applications/mousetrap.desktop" \
        "$data/icons/hicolor/256x256/apps/mousetrap.png" \
        "$config/systemd/user/$unit"
    systemctl --user daemon-reload 2>/dev/null || true
    for file in "$config/hypr/bindings.lua" "$config/hypr/hyprland.lua" "$config/hypr/hyprland.conf"; do
        [ -f "$file" ] || continue
        cp "$file" "$file.bak.mousetrap"
        if strip_block "$file"; then
            say "Removed the Mousetrap shortcut from $file"
            hypr_running && { hypr_apply "$file" "$file.bak.mousetrap" || true; }
        fi
        rm -f "$file.bak.mousetrap"
    done
    if [ -e "$rules" ] || [ -e "$modules" ]; then
        if confirm "Remove the input-access rule ($rules)? It needs sudo."; then
            sudo rm -f "$rules" "$modules"
            sudo udevadm control --reload
        fi
    fi
    echo "Your settings stay in $config/mousetrap (delete it to forget them)."
}

# Puts the release (or a local build) in a temporary directory, laid out
# like the release tarball: binaries, icon and packaging files side by side.
fetch() {
    local dir="$1" here="" local_root
    here="$(cd "$(dirname "${BASH_SOURCE[0]:-}")" 2>/dev/null && pwd || true)"
    local_root="$here/packages/linux"
    if [ -n "$here" ] && [ -x "$local_root/target/release/mousetrap" ] && [ -z "${MOUSETRAP_VERSION:-}${MOUSETRAP_URL:-}" ]; then
        say "Installing the local build from $local_root/target/release"
        cp "$local_root/target/release/mousetrap" "$local_root/target/release/mousetrap-settings" \
            "$local_root/assets/AppIcon.png" "$local_root"/packaging/* "$dir/"
        return
    fi
    local arch asset url
    arch="$(uname -m)"
    case "$arch" in
        x86_64 | aarch64) ;;
        arm64) arch=aarch64 ;;
        *) die "Mousetrap has no $arch build yet; build it from source (see packages/linux in the repo)." ;;
    esac
    asset="mousetrap-linux-$arch.tar.gz"
    if [ -n "${MOUSETRAP_URL:-}" ]; then
        url="$MOUSETRAP_URL"
    elif [ -n "${MOUSETRAP_VERSION:-}" ]; then
        url="https://github.com/$repo/releases/download/$MOUSETRAP_VERSION/$asset"
    else
        url="https://github.com/$repo/releases/latest/download/$asset"
    fi
    say "Downloading $url"
    curl -fsSL "$url" -o "$dir/$asset" || die "Could not download $asset."
    tar -xzf "$dir/$asset" -C "$dir" --strip-components=1
}

install_files() {
    local dir="$1"
    install -Dm755 "$dir/mousetrap" "$bin_dir/mousetrap"
    install -Dm755 "$dir/mousetrap-settings" "$bin_dir/mousetrap-settings"
    # An absolute Exec: the desktop portal looks this entry up to know who
    # Mousetrap is (for the global shortcut), and rejects it when the binary
    # is not on its own PATH, which rarely includes ~/.local/bin.
    install -d "$data/applications"
    sed "s|^Exec=mousetrap |Exec=$bin_dir/mousetrap |" "$dir/mousetrap.desktop" > "$data/applications/mousetrap.desktop"
    install -Dm644 "$dir/AppIcon.png" "$data/icons/hicolor/256x256/apps/mousetrap.png"
    install -Dm644 "$dir/$unit" "$config/systemd/user/$unit"

    local missing
    missing="$(ldd "$bin_dir/mousetrap" "$bin_dir/mousetrap-settings" 2>/dev/null | awk '/not found/ {print $1}' | sort -u | tr '\n' ' ')"
    [ -z "$missing" ] || warn "Missing libraries: $missing(on Arch: sudo pacman -S --needed gtk4 libadwaita libxkbcommon)"
}

restart_daemon() {
    if systemctl --user show-environment >/dev/null 2>&1; then
        systemctl --user daemon-reload
        systemctl --user enable "$unit" >/dev/null 2>&1
        systemctl --user restart "$unit" || true
    else
        "$bin_dir/mousetrap" quit >/dev/null 2>&1 || true
        sleep 0.5
        "$bin_dir/mousetrap" open >/dev/null 2>&1 || true
    fi
    # Wait for the new daemon to answer before asking it anything.
    for _ in $(seq 20); do doctor_ok daemon && return; sleep 0.25; done
}

# Lets Mousetrap read keyboards and mice and create its own virtual keyboard
# through uinput, so it never has to take the keyboard focus (which closes
# open menus in other apps). The rule grants access to whoever is logged in
# at the seat, like a game controller.
setup_input_access() {
    local dir="$1"
    doctor_ok keyboard-access && return
    echo
    say "Input access"
    echo "Mousetrap works best when it can read your keyboard directly: menus stay open"
    echo "and shortcuts keep working while the grid is up. This installs a udev rule that"
    echo "gives the logged-in user access to keyboards, mice and /dev/uinput."
    if ! confirm "Install it now? It needs sudo."; then
        echo "Skipped. Run the installer again any time to set it up."
        return
    fi
    sudo install -Dm644 "$dir/70-mousetrap.rules" "$rules"
    echo uinput | sudo tee "$modules" >/dev/null
    sudo modprobe uinput || true
    sudo udevadm control --reload
    sudo udevadm trigger --action=change --subsystem-match=input --subsystem-match=misc
    sudo udevadm settle || true
    restart_daemon
    if doctor_ok keyboard-access; then
        say "Input access is on."
    else
        warn "The rule is installed; log out and back in to apply it."
    fi
}

# Hyprland binds keys itself, so the grid needs a bind there. Asks first, adds
# one marked block to your config, and undoes it if Hyprland rejects it.
setup_shortcut() {
    hypr_running || {
        echo
        say "Shortcut"
        echo "Bind a key in your compositor to: $bin_dir/mousetrap toggle"
        return
    }
    command -v hyprctl >/dev/null || return
    doctor_ok hyprland-shortcut && return
    local file
    file="$(hypr_config)"
    [ -n "$file" ] || { warn "No Hyprland config found; bind a key to: global, mousetrap:toggle"; return; }
    echo
    say "Shortcut"
    echo "Pick a Hyprland shortcut to show the grid. It goes in $file and replaces"
    echo "anything else bound to it (on Omarchy, Super+Shift+Space toggles the top bar)."
    local keys
    keys="$(ask "Shortcut [SUPER + SHIFT + SPACE], or n to skip:" "SUPER + SHIFT + SPACE")"
    case "$keys" in [nN] | [nN][oO]) echo "Skipped. Bind a key to: global, mousetrap:toggle"; return ;; esac
    # Modifiers in capitals, the key as an xkb name in lower case (Hyprland
    # silently ignores upper-case keysyms such as COMMA). The unbind keeps the
    # spelling typed, which is how other configs (Omarchy's included) bind it.
    keys="$(printf '%s' "$keys" | sed 's/ *+ */ + /g; s/^ *//; s/ *$//')"
    local key="${keys##* + }" mods=""
    [ "$key" = "$keys" ] || mods="$(printf '%s' "${keys% + *}" | tr '[:lower:]' '[:upper:]')"
    local unbind_keys="${mods:+$mods + }$key"
    # Space by its keycode: Hyprland drops some SHIFT + space keysym binds.
    key="$(printf '%s' "$key" | tr '[:upper:]' '[:lower:]')"
    [ "$key" = "space" ] && key="code:65"
    local bind_keys="${mods:+$mods + }$key"

    cp "$file" "$file.bak.mousetrap"
    strip_block "$file" || true
    if [ "${file##*.}" = "lua" ]; then
        cat >>"$file" <<EOF

-- $begin_mark (\`install.sh --uninstall\` removes it)
hl.unbind("$unbind_keys")
hl.bind("$bind_keys", hl.dsp.global("mousetrap:toggle"), { description = "Toggle Mousetrap" })
-- $end_mark
EOF
    else
        local conf_mods="${mods// + / }"
        cat >>"$file" <<EOF

# $begin_mark (\`install.sh --uninstall\` removes it)
unbind = $conf_mods, ${unbind_keys##* + }
bindd = $conf_mods, $key, Toggle Mousetrap, global, mousetrap:toggle
# $end_mark
EOF
    fi
    if hypr_apply "$file" "$file.bak.mousetrap"; then
        sleep 0.5
        if doctor_ok hyprland-shortcut; then
            say "$unbind_keys now shows the grid."
        else
            warn "Added the shortcut, but Hyprland does not list it yet; check $file."
        fi
    fi
    rm -f "$file.bak.mousetrap"
}

main() {
    [ "$(uname -s)" = "Linux" ] || die "This installer is for Linux. On macOS: brew install pablopunk/brew/mousetrap"
    case "${1:-}" in
        --uninstall) uninstall; return ;;
        "") ;;
        *) die "Usage: install.sh [--uninstall]" ;;
    esac
    [ -n "${WAYLAND_DISPLAY:-}" ] || warn "No Wayland session here; Mousetrap needs one (Hyprland, Sway, or another wlroots-style compositor)."

    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    local dir="$tmp"
    fetch "$dir"
    install_files "$dir"
    restart_daemon
    say "Installed Mousetrap $("$bin_dir/mousetrap" --version 2>/dev/null | awk '{print $NF}') in $bin_dir"
    setup_input_access "$dir"
    setup_shortcut
    echo
    say "Done. Mousetrap is in your tray and starts with your session."
    echo "Settings: click the tray icon, or run: mousetrap settings"
    case ":$PATH:" in *":$bin_dir:"*) ;; *) echo "Add $bin_dir to your PATH to use the mousetrap command." ;; esac
}

main "$@"
