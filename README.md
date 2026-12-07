# runeshell

Unified Rust + Luau Wayland desktop shell built on [Rune](https://github.com/anomalyco/rune) (`wgpu` + `zwlr_layer_shell_v1`) and `strata-kit` (from `../strata`, `strata-next` branch). Replaces both Omarchy's Quickshell bar and a separate `omarchy-startmenu` daemon with a single warm `wgpu` process hosting a multi-monitor 5-zone `.luau` status bar, anchored popups/panels, fullscreen HUD overlays, an in-process embedded Start Menu, and a schema-driven Unified Interactive Settings window.

## Workspace Architecture

| Crate / Path | Responsibility |
| --- | --- |
| `runeshell` (`src/main.rs`, `src/cli.rs`) | Unified CLI + daemon entrypoint (`daemon`, `preview`, `settings`, `ipc`) and multi-call `omarchy-startmenu` `argv[0]` shim. |
| `crates/runeshell-ipc` | JSON-line Unix domain socket IPC (`$RUNESHELL_SOCKET` / `$XDG_RUNTIME_DIR/runeshell.sock`) and zero-dependency `sd_notify` readiness signaling. |
| `crates/runeshell-services` | Shared background `tokio` + `zbus` + `inotify` service bus: zero-fork Hyprland IPC (`.socket.sock` + `.socket2.sock`), `shell.json`/`shell.toml` & live Omarchy Quattro theme watchers, StatusNotifierWatcher/DBusMenu tray, MPRIS2, NetworkManager, UPower/PowerProfiles, PipeWire, Wayland idle-inhibit, Fcitx5, Hokum DND, IANA timezone/astronomy helpers, and async HTTP/process/socket I/O. |
| `crates/runeshell-luau` | Sandboxed Luau VM (`mlua`, `unsafe_code = "deny"`), `ExtensionManager`, declarative `ViewNode` IR, capability-enforced `shell.*` host bindings, `manifest.toml` `settings_schema`, and `inotify` `ExtensionWatcher` (<5ms live hot-reload). |
| `crates/runeshell-core` | `ShellComponent` trait, multi-monitor `wl_output` hotplug & per-output `zwlr_layer_shell_v1` exclusive-zone struts, fullscreen passthrough, `DisplayCutouts`, `TooltipManager`, `PopupCoordinator`, `RealHostBridge`, `ShellControllerSettingsHost`, and unified `ShellHost` mounting the embedded Start Menu and Unified Settings. |
| `crates/runeshell-components` | 5-zone bar layout engine, optical Nerd Font / Omarchy icon chrome, `LuauStatusBar`, `LuauPanelSurface`, `LuauHudSurface`, `ViewNode` → Rune/`strata-kit` renderer, and `QuickPanel`. |
| `crates/startmenu-{omarchy,style,app}` | In-process embedded Start Menu / Omacast overlay and expanded Unified Interactive Settings window (Appearance, Bar 5-zone builder, Launcher, schema-driven Widgets & Extensions, System & Integrations, About & Diagnostics). |
| `extensions/*/` | 16 bundled `--!strict` `.luau` extensions implementing the full Omarchy bar & panels (`local.omarchy-startmenu`, `omarchy.workspaces`, `omarchy.indicators`, `omarchy.weather`, `felixzsh.key-visualizer`, `omarchy.system-update`, `omarchy.clock`, `omarchy.elsewhen`, `omarchy.tray`, `omarchy.keyboard-layout`, `omarchy.media`, `omarchy.network`, `omarchy.mv7plus`, `omarchy.power`, `omarchy.monitor`, `io.github.ilkaydnc.omargb`). |
| `types/runeshell.d.luau` | Strict Luau type definitions for `shell.*` and `ui.*` (`luau-lsp` / `luau-analyze`). |
| `systemd/runeshell.service` | Single `Type=notify` systemd user unit replacing Quickshell and `omarchy-startmenu.service`. |
| `dev/hyprland/hyprland-dev.lua` & `scripts/hyprland-dev.sh` | Isolated nested Hyprland (`WAYLAND-1`) development harness hosting the unified `runeshell daemon` + Hokum without touching the host compositor. |

## `.luau` Extensions & Live Hot-Reload

`runeshell` discovers bundled extensions in precedence order:
1. `--extensions-dir <path>` CLI flag
2. `RUNESHELL_EXTENSIONS_DIR` environment variable
3. `<exe_dir>/../share/runeshell/extensions`
4. `./extensions`

User extensions in `~/.config/runeshell/extensions/<id>/` override bundled defaults by `manifest.id`. Saving any `.luau` file or `manifest.toml` triggers `inotify` live hot-reload via `ExtensionWatcher`, and runtime errors in any extension are isolated to an urgent error badge without affecting the rest of the shell.

## Multi-Call `omarchy-startmenu` Shim & Unified Settings

- `runeshell settings [page]` opens the Unified Interactive Shell Settings window (`appearance`, `bar`, `launcher`, `extensions`, `system`, `about`).
- Symlinking `omarchy-startmenu -> /usr/bin/runeshell` activates transparent CLI shim mode, translating `toggle [route]`, `summon [route]`, `close`, `refresh`, `pin <id>`, `unpin <id>`, `settings [page]`, `status`, `ping`, and `quit` onto the unified `runeshell.sock` daemon.

## Local Install & Uninstall (`mise`)

For single-command local user installation (into `~/.local/bin`, `~/.local/share/runeshell`, and `~/.config/systemd/user/runeshell.service`):

```bash
# Preview every action without touching disk or services
./scripts/install-local.sh --dry-run

# Build release binary, install RuneShell + bundled extensions + Luau types,
# disable standalone omarchy-startmenu.service, disable Quickshell's omarchy.bar
# in ~/.config/omarchy/shell.json, enable runeshell.service, and rebind SUPER + SPACE
mise run install-local

# Inspect or restart the user service
mise run service-status
mise run service-restart

# Uninstall RuneShell and restore the full default Omarchy bar, menu, and SUPER + SPACE binding
# (preserves ~/.config/runeshell unless `--purge-config` is passed)
mise run uninstall-local
# or purge user config too:
mise run uninstall-local -- --purge-config
```

Both `scripts/install-local.sh` and `scripts/uninstall-local.sh` support `--dry-run` and `BIN_DIR`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, and `OMARCHY_PATH` overrides.

## Manual System-Wide Cutover (`systemd/runeshell.service`)

```bash
cargo build --release
sudo install -Dm755 target/release/runeshell /usr/bin/runeshell
sudo ln -sf /usr/bin/runeshell /usr/bin/omarchy-startmenu
sudo mkdir -p /usr/share/runeshell
sudo cp -r extensions /usr/share/runeshell/extensions
sed -e 's|@BIN@|/usr/bin/runeshell|g' \
    -e 's|@EXTENSIONS_DIR@|/usr/share/runeshell/extensions|g' \
    systemd/runeshell.service \
  | install -Dm644 /dev/stdin ~/.config/systemd/user/runeshell.service
systemctl --user disable --now omarchy-startmenu.service 2>/dev/null || true
systemctl --user daemon-reload
systemctl --user enable --now runeshell.service
```

## Running in a Windowed Development Instance of Hyprland

```bash
mise run hypr-dev
# or directly:
./scripts/hyprland-dev.sh
```

This opens a resizable nested Hyprland window (`WAYLAND-1`, default `1440x900@60`) running the single unified `runeshell daemon` with `RUNESHELL_EXTENSIONS_DIR=./extensions` and embedded Start Menu.

### Nested Hyprland Keybindings (`ALT` modifier)

- `Alt + Space` / `Alt + Shift + Space`: Toggle the in-process Start Menu (`root` / `apps` route)
- `Alt + S`: Open Unified Interactive Shell Settings (`runeshell settings`)
- `Alt + D`: Toggle `QuickPanel`
- `Alt + T` / `Alt + F` / `Alt + R`: Cycle theme, toggle floating bar, or reload live theme/config/Hyprland
- `Alt + 1..5` / `Alt + Shift + 1..5`: Switch or move windows across workspaces
- `Alt + N` / `Alt + V` / `Alt + B` / `Alt + Shift + N`: Hokum Notifications, Sound, Bluetooth, or test card
- `Alt + ,` / `Alt + Shift + ,` / `Alt + Ctrl + ,`: Dismiss notification, dismiss all, or toggle Hokum DND
- `Alt + Return` / `Alt + Q` / `Alt + Shift + E`: Terminal, kill active window, or exit nested Hyprland

### Driving the Dev Instance Over IPC from Your Host Terminal

```bash
mise run hypr-ipc -- status
mise run hypr-ipc -- list
mise run hypr-ipc -- call shell toggle-launcher
mise run hypr-ipc -- call shell settings bar
mise run hypr-ipc -- call omarchy.clock toggle
mise run hypr-ipc -- call omarchy.indicators refresh
mise run hypr-ipc -- call media status
mise run hypr-ipc -- call omargb status
mise run hypr-ipc -- call key-visualizer toggle
mise run hypr-ipc -- call status-bar toggle-floating
mise run hypr-ipc -- call shell cycle-theme
```

## Standalone Preview & Quality Checks

```bash
mise run dev                  # Floating preview window (no nested compositor needed)
mise run check                # fmt, compile, clippy, test, ext-test, luau-check, typos, hypr-verify, hokum-verify
mise run test                 # Isolated headless workspace test suite
mise run ext-test             # Full 16-extension end-to-end integration test
mise run install-scripts-test # Isolated TempDir tests for install-local.sh and uninstall-local.sh
mise run hypr-verify          # Validate dev/hyprland/hyprland-dev.lua with Hyprland --verify-config
```
