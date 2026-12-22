# Mousetrap

> Get it? It kills the mouse.


<p align="center">
  <img width="128" height="128" alt="icon" src="https://github.com/pablopunk/mousetrap/blob/main/assets/AppIcon.png?raw=true" />
</p>
<p align="center">
<span>Touch your screen. But not really.</span>
<img width="100%" alt="explain" src="https://github.com/pablopunk/mousetrap/blob/main/assets/keyboard-keys-screen.png?raw=true" />
</p>


https://github.com/user-attachments/assets/7aa6cd9a-ce6a-49e1-9844-28a37eb02382



## Install


```bash
brew install pablopunk/brew/mousetrap
```

Or grab the latest release from the [releases page](https://github.com/pablopunk/mousetrap/releases).

## Features

- ⚡ Native, lightweight, fast. Lives in your menu bar.
- 💅 Custom keyboard shortcuts.
- 🌐 Real keys, read from your current keyboard layout.
- 🎯 Three-step nested grid for fast, precise targeting.
- ✨ Multi-key chord targeting: press adjacent keys like `zx` or `aszx` to aim between cells or at shared corners.
- 🖱️ Free mouse mode. Use your arrow keys to move the cursor, click, double-click, right-click, and drag with as much precision as you want.
- 👀 Optional pulse reveal mode to fade the grid and better see what's underneath.
- 👨‍💻 Free and open source.

## Usage

- Use your keyboard shortcut to trigger the fullscreen grid.
- The grid follows your real keyboard layout.
- There are 3 nested grids to quickly narrow down the target.
- Press a key to focus that cell and continue refining.
- You can also press adjacent keys together, like `zx` or `aszx`, to target the midpoint or corner between cells.
- Chords work on every grid level: on earlier grids they recenter the next refinement, and on the final grid they click that exact point.
- At any point you can hit any arrow key to move the mouse freely, hit Enter to click, hit Enter twice to double-click, use Shift+Enter to right-click, or use Shift+arrow keys to drag.

## Development

```bash
make build
make run
```

## Linux

A native Linux implementation for Wayland compositors (Hyprland, sway, …)
lives in [`packages/linux`](packages/linux/README.md): a tray-resident daemon
with a layer-shell grid, evdev keyboard capture, and uinput clicks — no
compositor keybindings required. See the [Linux README](packages/linux/README.md).

## Releases

Release from a clean `main` that matches `origin/main`:

```bash
make release VERSION=0.6.0
```

It bumps `VERSION`, commits, tags `v0.6.0` and pushes. The tag starts the `Release` GitHub Action, which builds, signs and notarizes `Mousetrap.app`, publishes the GitHub release, commits the signed `appcast.xml` that Sparkle reads for automatic updates, and updates the Homebrew cask. Run `gh workflow run Release` for a dry run that publishes nothing.

Repository secrets: `MACOS_CERT_P12_BASE64` and `MACOS_CERT_PASSWORD` (the "Developer ID Application" identity as p12), `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, `SPARKLE_PRIVATE_KEY` (`./scripts/generate-keys.sh -x <file>` exports it from the `mousetrap` keychain account) and `GH_PAT` (contents write on `pablopunk/homebrew-brew`).

## Acknowledgements

Other apps I've used that haven't worked for me, but have definitely pushed me to create this app:

- [Mouseless](https://mouseless.click/). Probably my favorite one, I was subscribed for a few months. Issues: not free, not open source. I'm happy to pay but it just adds friction for new setups. Also the config was quite complex. I did achieve a good enough workflow with it but I've never liked it as much as I like Mousetrap now.
- [NoMouse](https://github.com/madanlalit/no-mouse). How on earth is it not possible to edit the default shortcut? Especially it being something so popular, for example, on code editors. Not to mention neither of the other settings can be customized. I still want to mention that it's a very nice app if you don't care about those.
- [Shortcat](https://shortcat.app/). Lovely idea! I was really excited to use it, and I did for a while. But it does not match as many items on screen as I would like it to and found myself still using the mouse a ton.
- [Superkey](https://superkey.app/). Just like Shortcat, but paid and closed source.
