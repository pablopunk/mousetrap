# Rules for Agents

## Follow these rules

Not following these rules have caused bugs in the past, so please do:

* Overlay windows/panels must remain non-activating (`NSPanel` + non-activating behavior); showing the grid must not make Mousetrap the focused app or collapse transient UI in other apps.
* Keyboard input for grid/free-mouse flows must be handled through the global event tap / `KeyboardInterceptor`, not by relying on the overlay window becoming key/main.
* Programmatic cursor movement and drag events must be marked as synthetic and explicitly ignored by mouse-movement observers to avoid cancelling Mousetrap from its own events.
* Any free-mouse state transition must preserve teardown invariants in order: cancel pending click, end active drag, stop interceptors/indicators as needed, and clear unsafe-state timers when returning to safe state.
* Cursor movement, clamping, and target selection must be correct across multiple displays, including focused-window screen resolution, per-display coordinates, and screen-edge behavior.
* Hiding the menu bar icon must never make the app unreachable; reopening or reactivating the app must restore `showMenuBarIcon` / `MenuBarExtra` visibility.
* Sparkle is only active in release builds: `build-app.sh` writes `SUFeedURL`/`SUPublicEDKey` into `Info.plist` when `CONFIGURATION=release`, and `AppUpdater` does nothing without them, so `make run` ("Mousetrap Dev.app") never updates itself.
* Sign the app without `--deep`: `scripts/embed-sparkle.sh` signs `Sparkle.framework` inside out, as Sparkle requires.
* Never modify the user's Hyprland (or other compositor/system) configuration without explicit, narrow approval. Mousetrap must not claim global keybindings by itself; keyboard shortcuts are user-defined. The only exception is `install.sh`, which asks first, writes one marked block, undoes it if Hyprland reports an error, and removes it on `--uninstall`.
* The Linux app is a tray-resident daemon (StatusNotifierItem), like the macOS menu bar app; activation from the tray must work without any compositor keybinds.
* The Linux daemon must never exit abruptly while a tray host may have in-flight DBus interactions with it; teardown must deliver its DBus replies first and exit on a delay.
