# runeshell

Prototype Rust desktop shell runtime built on [Rune](https://github.com/anomalyco/rune) (`wgpu` + `zwlr_layer_shell_v1`) and `strata-kit` (from `../strata`, `strata-next` branch), modeled after Quickshell's modular multi-surface shell architecture and `../startmenu-concept`'s warm daemon and zero-fork IPC patterns.

## Workspace Architecture

| Crate / Path | Responsibility |
| --- | --- |
| `runeshell` (`src/main.rs`) | Thin CLI + daemon entrypoint (`daemon`, `preview`, `ipc`). |
| `crates/runeshell-ipc` | JSON-line Unix domain socket IPC (`$RUNESHELL_SOCKET` / `$XDG_RUNTIME_DIR/runeshell.sock`) and zero-dependency `sd_notify` readiness signaling. |
| `crates/runeshell-services` | Reactive service hub: zero-fork Hyprland IPC (`.socket.sock` queries + `.socket2.sock` live event stream), `../startmenu-concept` launcher IPC (`RUNESHELL_LAUNCHER_SOCKET`), Anomalyco's Hokum (`hokum dnd --json --watch`, Sound, Bluetooth, notifications), local wall-clock ticker, and live Omarchy Quattro / bundled `strata-kit` theme resolution. |
| `crates/runeshell-core` | Quickshell-style `ShellComponent` trait, declarative `SurfaceSpec` / `SurfacePlacement`, multi-overlay `ShellHost` on a single warm windowless Rune `App`, IPC target dispatch, and standalone preview window. |
| `crates/runeshell-components` | Demonstrated Strata-styled components: `StatusBar` (top layer-shell bar with `START` launcher trigger, live Hyprland workspaces, active window, Hokum `Vol`/`BT`/`Notif`+`DND` group, theme chip, clock, and panel toggle) and `QuickPanel` (toggleable top-right control drawer). |
| `dev/hyprland/hyprland-dev.lua` | Isolated nested Hyprland Lua configuration (`WL-1` windowed output, `ALT` keybindings including `Alt+Space` for `omarchy-startmenu` and Hokum notification/Sound/Bluetooth binds, `hyprland.start` launching `runeshell daemon`, `omarchy-startmenu daemon`, and `hokum service`). |
| `dev/hokum/config.kdl` & `dev/hokum/themes/runeshell.kdl` | Isolated Hokum config and custom `RuneShell` KDL theme matching `StatusBar`, `QuickPanel`, and `startmenu-concept` (auto-synced live by `runeshell` whenever the shell theme changes). |
| `scripts/fetch-hokum.sh` | Downloads and SHA-256 verifies the `dev` channel build of Anomalyco's Hokum into `.cache/hokum/hokum`. |
| `scripts/hyprland-dev.sh` | Builds and launches `runeshell` inside a windowed, isolated development instance of Hyprland without touching the host compositor session. |
| `scripts/hyprland-dev-ipc.sh` | Sends `runeshell ipc` commands from your host terminal directly to the active nested Hyprland dev instance. |

## Running in a Windowed Development Instance of Hyprland

```bash
mise run hypr-dev
# or directly:
./scripts/hyprland-dev.sh
```

This opens a resizable nested Hyprland window (`WL-1`, default `1440x900@60`) with `runeshell daemon` automatically mounted as real `zwlr_layer_shell_v1` surfaces inside it.

### Nested Hyprland Keybindings (`ALT` modifier)

`ALT` is used inside the nested Hyprland instance so shortcuts never conflict with host `SUPER` bindings:

- `Alt + Space`: Toggle the `../startmenu-concept` (`omarchy-startmenu`) launcher overlay (isolated dev socket)
- `Alt + Shift + Space`: Open `omarchy-startmenu` directly to the `apps` route
- `Alt + N` / `Alt + V` / `Alt + B`: Open Hokum Control Center on Notifications, Sound, or Bluetooth
- `Alt + Shift + N`: Send a test notification card via `notify-send` into Hokum
- `Alt + ,` / `Alt + Shift + ,` / `Alt + Ctrl + ,`: Dismiss newest notification, dismiss all, or toggle Hokum Do Not Disturb
- `Alt + 1..5`: Switch Hyprland workspaces (updates `StatusBar` live via `.socket2.sock`)
- `Alt + Shift + 1..5`: Move focused window to workspace `1..5`
- `Alt + Return`: Launch a terminal inside the nested Hyprland window
- `Alt + D`: Toggle the `QuickPanel` overlay via `runeshell ipc`
- `Alt + T`: Cycle live Omarchy / bundled Strata themes across all surfaces
- `Alt + F`: Toggle `StatusBar` between edge-to-edge docked and floating island mode
- `Alt + R`: Reload live theme and Hyprland state
- `Alt + Q`: Close the active window
- `Alt + Shift + E`: Exit the nested Hyprland instance

### Driving the Dev Instance Over IPC from Your Host Terminal

```bash
mise run hypr-ipc -- status
mise run hypr-ipc -- list
mise run hypr-ipc -- toggle quick-panel
mise run hypr-ipc -- call shell toggle-launcher
mise run hypr-ipc -- call shell toggle-launcher apps
mise run hypr-ipc -- call shell test-notification
mise run hypr-ipc -- call shell toggle-dnd
mise run hypr-ipc -- call shell open-hokum sound
mise run hypr-ipc -- call status-bar toggle-floating
mise run hypr-ipc -- call shell cycle-theme
mise run hypr-ipc -- call shell workspace 2
```

## Standalone Preview & Quality Checks

```bash
mise run dev         # Floating preview window (no nested compositor needed)
mise run check       # fmt, compile, clippy, isolated headless tests, typos, hypr-verify
mise run test        # Isolated headless test suite
mise run hypr-verify # Validate dev/hyprland/hyprland-dev.lua with Hyprland --verify-config
```

## Notes on Upstream Rune Layer-Shell Capabilities (`rev 657ec3e`)

Rune's `zwlr_layer_shell_v1` backend (`crates/rune/src/platform/layer_shell/surface.rs`) currently mounts overlays on `Layer::Overlay` with `exclusive_zone = 0` for `Edge`/`Rect` placements (`-1` for `FullScreen`) and supports `ScreenEdge::Top` / `ScreenEdge::Bottom`. To reserve tiled window space natively across Wayland compositors without compositor-specific config workarounds, `crates/runeshell-core/src/exclusive_zone.rs` runs a thin zero-`unsafe` `zwlr_layer_shell_v1` strut shim (`Layer::Top`, empty input region, `KeyboardInteractivity::None`) that sets `exclusive_zone` dynamically (38 px docked, 46 px floating, 0 px hidden) and forwards live output resize widths back to bar surfaces. For full Quickshell parity, future upstream Rune additions would expose configurable `exclusive_zone`, `Layer::Background | Bottom | Top | Overlay`, `Left`/`Right` edges, and multi-edge anchor stretching directly on `OverlayOptions`.
