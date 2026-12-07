# RuneShell — Omarchy Bar Parity, `.luau` Extension Architecture, In-Process Start Menu & Unified Settings

This document specifies all work items required to bring `runeshell` to full functional, visual, and behavioral parity with your current Omarchy Quickshell bar (defined in `~/.config/omarchy/shell.json` and `~/.config/omarchy/shell.toml`), **excluding `omarchy.agents` and `com.omastorm.radar`**, architected around **`.luau` extensions** for all bar widgets/panels, embedding `../startmenu-concept` directly in-process, and expanding Start Menu's interactive Settings window to configure the entire shell.

---

## 1. Architecture: Rust Core Host + `.luau` Extensions

`runeshell` adopts the same separation of concerns that makes Quickshell ergonomic (fast native host services + hot-reloadable declarative widgets), while replacing Qt/QML (~600 MB) and Python bridges with a **single Rune + `wgpu` + Rust host** embedding the **Luau** VM (`mlua`, `--!strict` gradual typing, native `buffer` binary I/O, <5ms hot-reload, sandboxed execution):

| Layer | Language | Owns |
| --- | --- | --- |
| **Shell Chrome & Wayland Host** (`runeshell-core`) | Rust | Single Rune `App<()>` & `wgpu::Device`, multi-monitor `wl_output` hotplug, per-output exclusive-zone struts, 5-zone bar layout, fullscreen passthrough, floating tooltip host, `PopupCard` / `KeyboardPanel` / fullscreen HUD overlay management, focus priming, bar drag-reorder. |
| **Typed Async Host Services** (`runeshell-services`) | Rust | `tokio` + `zbus` (D-Bus) + `inotify` + HTTP + Unix/TCP sockets: Hyprland zero-fork IPC, StatusNotifierWatcher + DBusMenu, MPRIS2, NetworkManager, UPower/PowerProfiles, PipeWire nodes & peak levels, Hokum, Wayland idle-inhibit, theme/config watchers, IANA TZ/astronomy helpers. |
| **Embedded Start Menu & Unified Settings** (`startmenu-*`) | Rust | Native `OverlaySpec<MenuState>` mounted directly on `ShellHost`'s `App<()>` plus the expanded Strata Settings `WindowSpec<SettingsState>` covering every configurable shell, bar, launcher, and `.luau` extension option. |
| **Bar Widgets, Panels & Plugins** (`extensions/*/*.luau`) | **Luau (`.luau`)** | **All 15 active bar items** (Start Menu trigger, Workspaces, Indicators + 8 sub-indicators, Weather, Key Visualizer, System Update, Clock, Elsewhen, Tray UI, Keyboard Layout, Media, Network, MV7+, Power, Monitor, OmaRGB): declarative UI trees (`ui.*`), state machines, interaction handlers, popups/panels, custom 2D canvases (`ui.canvas`), settings schemas, and protocol clients (e.g., OpenRGB TCP via Luau `buffer`). |

### Why `.luau` + `ViewNode` IR Works Cleanly with Rune
- **Zero UI-thread blocking & crash isolation**: `.luau` scripts run with an instruction interrupt budget; runtime errors in one extension render an isolated error badge instead of crashing the bar or locking `KeyPolicy::Exclusive` desktop input.
- **Cached `ViewNode` IR**: `.luau` `render_*` functions return lightweight declarative tables lowered into a cached Rust `ViewNode` tree per extension. Rune's `SurfaceHost::view` walks the cached IR directly into `rune::El` + `strata-kit` primitives with zero VM re-entry during pure layout/hover repaints.
- **Zero `unsafe` in workspace crates**: `mlua`'s safe Rust API preserves `unsafe_code = "deny"` across the entire `runeshell` workspace.
- **Static typing & instant hot-reload**: Ship `types/runeshell.d.luau` for `luau-lsp` / `luau-analyze` (`--!strict`) and watch `~/.config/runeshell/extensions/` via `inotify` to reload edited widgets live in <5ms.

---

## 2. Current Bar Baseline & Scope

### Reference Bar Mapping (Left → Right)

Derived from `~/.config/omarchy/shell.json`, `~/.config/omarchy/shell.toml`, and your reference screenshot:

| Zone | Order | Current Omarchy ID | Implementation | Visibility / Notes | Work Item |
| --- | --- | --- | --- | --- | --- |
| **Bar Chrome** | — | `omarchy.bar` (`top`, `opaque`, `base-size = 12`, `border-width = 1`) | Rust Core | 26px height, 5-zone layout, multi-monitor, tooltips, popups, unified settings | `WI-01`–`WI-08` |
| `left` | 1 | `local.omarchy-startmenu` | **`.luau`** trigger + **Rust** embedded Start Menu | Omarchy icon (`\ue900`), left toggles in-process Start Menu, right opens terminal | `WI-07` |
| `left` | 2 | `omarchy.workspaces` | **`.luau`** + `shell.hyprland` | Per-monitor block (slots 1–5 + occupied 6–10 + guests), active layout glyph (`󱓻`/`󰝥`/`󰔶`) | `WI-09` |
| `centerBegin` | 3 | `omarchy.indicators` | **`.luau`** (container + 8 `.luau` indicators) | Active (`StayAwake` mug shown) + hover-revealed inactive controls | `WI-13` |
| `centerBegin` | 4 | `omarchy.weather` | **`.luau`** + `shell.http`/`fs` | Day/night WMO condition glyph + 480px forecast/location panel | `WI-16` |
| `centerBegin` | — | ~~`com.omastorm.radar`~~ | **Explicitly excluded** | Out of scope | — |
| `centerBegin` | 5 | `felixzsh.key-visualizer` | **`.luau`** + `shell.fs.watch` + HUD overlay | `󰌌` keyboard icon, settings popup, fullscreen click-through HUD + Combo mode | `WI-22` |
| `centerBegin` | 6 | `omarchy.system-update` | **`.luau`** + `shell.process`/`timer` | Conditional `` icon (hidden when system is up to date) | `WI-14` |
| `center` | 7 | `omarchy.clock` | **`.luau`** + `shell.timer` | `dddd HH:mm` (`Sunday 14:54`), alt `d MMMM 'W'ww yyyy`, 560px calendar panel | `WI-10` |
| `centerEnd` | 8 | `omarchy.elsewhen` | **`.luau`** + `ui.canvas` + `shell.tz` | `󰇧` globe icon, 340px world clock (5 cities) + interactive 3D globe | `WI-17` |
| `right` | 9 | `omarchy.tray` | **`.luau`** UI + Rust `shell.tray` SNI/DBusMenu | Collapsible `<` drawer + pinned `hokum` + DBusMenu & Manage Tray popups | `WI-11` |
| `right` | 10 | `omarchy.keyboard-layout` | **`.luau`** + `shell.hyprland`/`fcitx5` | Conditional 2–3 char layout/IME chip (hidden on single-layout setups) | `WI-15` |
| `right` | 11 | `omarchy.media` | **`.luau`** UI + Rust `shell.mpris` | `⏸ Lunares · Atmolifter` marquee + 320px album-art/source popup | `WI-12` |
| `right` | 12 | `omarchy.network` | **`.luau`** UI + Rust `shell.network` | Ethernet/Wi-Fi/restricted glyph + 380px stats, band, DNS, Wi-Fi manager | `WI-18` |
| `right` | — | ~~`omarchy.agents`~~ | **Explicitly excluded** | Out of scope | — |
| `right` | 13 | `omarchy.mv7plus` | **`.luau`** + `shell.pipewire`/`process` | Conditional Shure MV7+ mic glyph + 380px USB HID DSP control panel | `WI-20` |
| `right` | 14 | `omarchy.power` | **`.luau`** UI + Rust `shell.upower` | Conditional battery glyph + 380px 24h chart, charge limit & profiles panel | `WI-20` |
| `right` | 15 | `omarchy.monitor` | **`.luau`** + `ui.canvas` + `shell.hyprland` | Single/multi-monitor glyph + wheel brightness + 380px layout/rotation panel | `WI-19` |
| `right` | 16 | `io.github.ilkaydnc.omargb` | **`.luau`** (`buffer` + `shell.socket.tcp`) | Live RGB dot (`themeSync: true`) + pure-Luau OpenRGB SDK client & 400px panel | `WI-21` |

### Explicitly Excluded / Out-of-Bar Scope
- **`omarchy.agents`**: Excluded per request.
- **`com.omastorm.radar`**: Excluded per request.
- **`omarchy.notifications` & `omarchy.osd`**: Already in `disabledPlugins` in `~/.config/omarchy/shell.json`; Hokum continues to own desktop notifications and audio/Bluetooth OSD/control center.
- **`dock`**: `visibility: "off"` in `shell.json`.
- **Non-bar global plugins (`wmfeht.border-fx`, `omakade.guide`)** and non-bar shell subsystems (`lock`, `polkit`, `clipboard`, `emojis`, `image-picker`, `background`): Outside bar parity scope.

---

## 3. Roadmap & Work-Item Index

```mermaid
flowchart TD
    WI01["WI-01 Config & shell.json/toml"] --> WI03["WI-03 5-Zone Bar & Icons"]
    WI02["WI-02 Multi-Monitor & Struts"] --> WI03
    WI03 --> WI06["WI-06 Luau Extension Runtime & UI Bridge"]
    WI04["WI-04 Popups, Panels & Tooltips"] --> WI06
    WI05["WI-05 Async Service Runtime & D-Bus"] --> WI06
    WI06 --> WI07["WI-07 In-Process Start Menu"]
    WI07 --> WI08["WI-08 Unified Interactive Settings Window"]
    WI06 --> WI08
    WI06 --> WI09["WI-09..WI-15 Core .luau Widgets"]
    WI06 --> WI16["WI-16..WI-20 System Panel .luau Extensions"]
    WI06 --> WI21["WI-21..WI-22 3rd-Party .luau Extensions"]
    WI08 --> WI23["WI-23 Cutover & Verification"]
    WI09 --> WI23
    WI16 --> WI23
    WI21 --> WI23
```

| ID | Title | Phase | Primary Crates / Path | Complexity | Depends On |
| --- | --- | --- | --- | --- | --- |
| `WI-01` | Config System & Omarchy `shell.json`/`shell.toml` Parity | 1 · Core | `runeshell-services`, `runeshell-core` | Medium | — |
| `WI-02` | Multi-Monitor Bar, Per-Output Struts & Fullscreen Passthrough | 1 · Core | `runeshell-core`, `runeshell-services` | High | — |
| `WI-03` | 5-Zone Bar Layout Engine, Chrome & Optical Icon System | 1 · Core | `runeshell-components`, `runeshell-core` | Medium | `WI-01`, `WI-02` |
| `WI-04` | Anchored Popups, `KeyboardPanel` & Floating Tooltip Overlay Host | 1 · Core | `runeshell-core`, `runeshell-components` | High | `WI-02` |
| `WI-05` | Async Service Runtime (`tokio`/`zbus`/`inotify`) & Selective Wakeup | 1 · Core | `runeshell-services`, `runeshell-core` | High | — |
| `WI-06` | Luau Extension Runtime (`runeshell-luau`), `ViewNode` IR & Host API | 1 · Core | `crates/runeshell-luau`, `types/` | High | `WI-03`, `WI-04`, `WI-05` |
| `WI-07` | Embed `../startmenu-concept` In-Process + `.luau` Bar Trigger | 1 · Core | `runeshell-core`, `startmenu-*`, `extensions/startmenu/` | High | `WI-05`, `WI-06` |
| `WI-08` | Unified Interactive Settings Window (Expanding `startmenu-app/settings`) | 1 · Core | `startmenu-app/src/settings/`, `runeshell-core`, `runeshell-luau` | High | `WI-01`, `WI-06`, `WI-07` |
| `WI-09` | Workspaces (`extensions/workspaces/init.luau`) | 2 · Core `.luau` | `extensions/workspaces/`, `runeshell-services` | Medium | `WI-06` |
| `WI-10` | Clock & Calendar Panel (`extensions/clock/init.luau`) | 2 · Core `.luau` | `extensions/clock/` | Medium | `WI-06` |
| `WI-11` | System Tray (`extensions/tray/init.luau` + Rust SNI/DBusMenu) | 2 · Core `.luau` | `runeshell-services`, `extensions/tray/` | High | `WI-05`, `WI-06` |
| `WI-12` | Media Player (`extensions/media/init.luau` + Rust MPRIS2) | 2 · Core `.luau` | `runeshell-services`, `extensions/media/` | Medium | `WI-05`, `WI-06` |
| `WI-13` | Status Indicators Cluster (`extensions/indicators/*.luau` — 8 Indicators) | 2 · Core `.luau` | `runeshell-services`, `extensions/indicators/` | High | `WI-05`, `WI-06` |
| `WI-14` | System Update Indicator (`extensions/system-update/init.luau`) | 2 · Core `.luau` | `extensions/system-update/` | Low | `WI-06` |
| `WI-15` | Keyboard Layout & Fcitx5 IM (`extensions/keyboard-layout/init.luau`) | 2 · Core `.luau` | `runeshell-services`, `extensions/keyboard-layout/` | Medium | `WI-05`, `WI-06` |
| `WI-16` | Weather Widget & Forecast Panel (`extensions/weather/init.luau`) | 3 · Panel `.luau` | `extensions/weather/` | Medium | `WI-06` |
| `WI-17` | World Clock & 3D Globe (`extensions/elsewhen/*.luau`) | 3 · Panel `.luau` | `extensions/elsewhen/`, `runeshell-services` | High | `WI-06` |
| `WI-18` | Network Status & Management (`extensions/network/init.luau` + NM D-Bus) | 3 · Panel `.luau` | `runeshell-services`, `extensions/network/` | High | `WI-05`, `WI-06` |
| `WI-19` | Monitor & Display Arrangement (`extensions/monitor/init.luau`) | 3 · Panel `.luau` | `extensions/monitor/`, `runeshell-services` | High | `WI-02`, `WI-06` |
| `WI-20` | Power/Battery (`extensions/power/`) & Shure MV7+ (`extensions/mv7plus/`) | 3 · Panel `.luau` | `runeshell-services`, `extensions/{power,mv7plus}/` | Medium–High | `WI-05`, `WI-06` |
| `WI-21` | OmaRGB Pure-Luau OpenRGB Client & Panel (`extensions/omargb/`) | 4 · Plugin `.luau` | `extensions/omargb/` | Medium | `WI-06` |
| `WI-22` | Key Visualizer HUD & Settings (`extensions/key-visualizer/`) | 4 · Plugin `.luau` | `extensions/key-visualizer/` | Medium | `WI-06` |
| `WI-23` | Production Cutover, Systemd Unit & Parity Verification | 5 · Ship | `runeshell`, `scripts/`, `systemd/` | Medium | All |

---

## Phase 1 — Core Shell, Luau Runtime, Embedded Start Menu & Unified Settings

### WI-01: Configuration System & Omarchy `shell.json` / `shell.toml` Parity
**Current gap:** Bar layout, height, widget order, floating margins, and module settings are hardcoded in `crates/runeshell-components/src/status_bar.rs` and `crates/runeshell-core/src/surface.rs`.

**Requirements:**
1. **Read & write Omarchy config schemas** (supporting `~/.config/runeshell/` or direct sync with `~/.config/omarchy/shell.{json,toml}`):
   - `bar.position`: `"top"` | `"bottom"` | `"left"` | `"right"` (user default: `"top"`).
   - `bar.background`: `"opaque"` | `"glassy"` | `"none"` (user default: `"opaque"`).
   - `bar.layout`: 5 zones (`left`, `centerBegin`, `center`, `centerEnd`, `right`) plus `tray` drawer section, where each entry is `{ id, ...inlineSettings }` (e.g., `clock.format`, `elsewhen.cities`, `tray.pinned`, `omargb.themeSync`, `omargb.off`) passed directly to the corresponding `.luau` extension.
   - `shell.toml` visual overrides: `[font] base-size` (default `12`, drives `fontScale = baseSize / 12.0`), `[hyprland] active-border-width`, `[popups] border-width`, `[tooltip] border-width`, `[launcher] border-width / border`.
   - `idle.screensaver` / `idle.lock` (`150` / `300`) for `StayAwake` / idle coordination.
2. **Hyprland geometry sync**: Query Hyprland over `.socket.sock` (`j/getoption decoration:rounding`, `j/getoption general:gaps_out`, `j/getoption animations:enabled`) on startup and `configreloaded` to drive `cornerRadius` (`0px`), `gapsOut` (popup margin), and `reduceMotion`.
3. **Atomic inline mutation API**: Provide `ShellConfig::update_entry_inline(ext_id, patch)` (exposed both to `.luau` extensions via `shell.config.update_self(patch)` and to the unified Settings window in `WI-08`) so changes persist atomically via temp-file + rename while preserving unknown fields.
4. **Live reload**: Watch `shell.json`, `shell.toml`, `settings.toml`, and `$XDG_STATE_HOME/omarchy/current/theme/*` via `inotify` instead of 400ms disk polling.

**Acceptance criteria:**
- Editing `bar.layout` order, widget inline settings, or `[font] base-size` updates the running bar immediately without restart.

---

### WI-02: Multi-Monitor Bar, Per-Output Struts & Fullscreen Passthrough
**Current gap:** `ShellHost` mounts a single `StatusBar` on `DisplayTarget::Primary` and `ExclusiveZoneManager` creates one `output = None` strut tracking a single width.

**Requirements:**
1. **`wl_output` registry & hotplug tracking**: Bind every `wl_output` global in `ExclusiveZoneManager` / `WaylandOutputTracker`, tracking `(wl_output_global_name <-> connector_name, logical_size, scale)` across hotplug add/remove.
2. **Dynamic per-monitor bar mounting**: Add `ShellController::mount_surface(...)` / `unmount_surface(id)` using Rune's runtime `AppHandle::overlay(...)` + `OverlayHandle::close()`, mounting one bar overlay per monitor targeting `DisplayTarget::Native(NativeDisplayId::Wayland(wl_output_global_name))`. Pass `monitor_name` and `monitor_size` into `SurfaceContext` and into every `.luau` extension's per-monitor render context.
3. **Per-output exclusive zones**: Maintain one invisible click-through `zwlr_layer_surface_v1` strut per `wl_output` supporting `Top`, `Bottom`, `Left`, `Right` edges. *(Upstream Rune follow-up: add native `Layer::Top` and `exclusive_zone` to `anomalyco/rune`'s `platform/layer_shell/surface.rs`.)*
4. **Bar hide/show toggle**: Watch `~/.local/state/omarchy/toggles/bar-off` + IPC `omarchy.bar syncHidden` / `toggle-bar`.
5. **Fullscreen passthrough**: Track Hyprland `fullscreen` per monitor; switch that monitor's bar to `OverlayInput::None` while covered by a fullscreen window (unless a bar drag is active).
6. **Display notch/cutout support**: Read `/usr/share/omarchy-platform/display-cutouts.json`; raise bar thickness to `max(barSize, notchFloor)` and place the center cluster beside `right` on notched top-bar monitors.

**Acceptance criteria:**
- Monitor hotplug dynamically creates/destroys bars and struts cleanly; fullscreen windows receive unobstructed edge clicks on their monitor only.

---

### WI-03: 5-Zone Bar Layout Engine, Chrome & Optical Icon System
**Current gap:** `StatusBar` is 38px tall with a hardcoded 3-part layout and plain ASCII text chips.

**Requirements:**
1. **Exact 5-zone layout geometry**:
   - Horizontal (`top`/`bottom`): `left` at left (`8px` margin); `right` at right (`8px` margin); `center` dead-centered (`round((bar_w - center_w) / 2)`); `centerBegin` attached flush to `center`'s left edge growing leftward; `centerEnd` attached flush to `center`'s right edge growing rightward.
   - Vertical (`left`/`right`): `left` top, `right` bottom, center zones stacked vertically centered.
   - Extension-driven slot rendering: Resolve every widget ID in `bar.layout` via the extension registry (`WI-06`).
2. **Omarchy sizing, typography & optical icon rendering** (scaled by `fontScale = baseSize / 12.0`):
   - Height: `26px` horizontal (`28px` vertical); `iconSlot = 27px`, `statusSlot = 21px`, `iconCanvas = 16px`, `iconSize = 12px`, `iconFont = 13px`.
   - Font stack: Register Nerd Font (`JetBrainsMono Nerd Font`) and the `omarchy` icon font alongside `strata-kit` fonts in `AppSpec::fonts`, plus crisp SVGs via `rune::icon` and `strata_kit::icons::{lucide, catppuccin}`.
   - Optical ink centering, standard hover/press fills (`0.04`/`0.08`/`0.18`/`0.22`), `0.9×` press scale, `1px` borders, `0px` corner radius (from Hyprland), and `2px` `Color.accent` inner-edge indicator under whichever extension currently owns an open popup/panel.
3. **Background modes & Quake console blend**: Support `"opaque"`, `"glassy"` (`omarchy-bar sync-glass`), and `"none"` (`omarchy-bar-text-color` + optional bottom-layer `EdgeMist`), blending clear/glassy to solid when `special:qconsole` is active.
4. **Empty-bar & widget drag gestures** *(Phase 1b)*: Double-click empty bar cycles `bar.background`; dragging empty bar moves bar edge; dragging widgets reorders across all 5 zones + `tray` drawer; dragging `>= 48px` off-bar removes widget and persists to `shell.json`.

**Acceptance criteria:**
- At `base-size = 12` and `background = "opaque"`, bar height, slot widths, glyph alignment, and zone centering match the reference screenshot pixel-for-pixel.

---

### WI-04: Anchored Popups, `KeyboardPanel` & Floating Tooltip Overlay Host
**Current gap:** Rune has no Wayland `xdg_popup`, `El::help` and `rune-kit` popovers clip inside the 26px bar surface, and `ShellHost` has no anchored popup or tooltip manager.

**Requirements:**
1. **Floating Bar Tooltip Overlay (`TooltipHost`)**:
   - Reusable `Overlay` (`OverlayInput::None`, `KeyPolicy::None`, `ContentSizing::Fit`, `OverlayPlacement::Rect`) positioned `6px` off the hovered bar element using layout rects captured via `El::on_layout`.
   - Exact Omarchy timing: **400ms** initial hover delay, **400ms** warm-handoff window (neighbor hover opens at **0ms**), 100ms stale-hover watchdog, `1px` `Color.tooltip.border`, `10px × 7px` padding.
2. **Anchored `PopupCard` Host** (used by `tray` menus/manage and `media`):
   - Overlay anchored centered beneath the invoking bar widget (`margin = Style.gapsOut`), clamped to monitor bounds, outside-click dismissal, single-active-popup enforcement.
3. **Full `KeyboardPanel` Host** (used by `weather`, `clock`, `elsewhen`, `network`, `mv7plus`, `power`, `monitor`, `omargb`, `key-visualizer`):
   - Fullscreen transparent dismiss backdrop (`OverlayPlacement::FullScreen`, `OverlayInput::All`) positioning the anchored card at `(anchor_x, bar_thickness + gaps_out)` clamped to screen edges.
   - **75ms focus priming**: `KeyPolicy::Exclusive` for 75ms on open → transitions to `KeyPolicy::OnDemand`.
   - **Single-click bar switching**: Clicks in the bar strip (`y < bar_thickness`) forward to hit-tested bar widget targets.
   - **Multi-monitor dismiss**: Transparent overlay twins on secondary monitors close the panel on outside click.
   - **Keyboard nav & panel cycling**: `j`/`k`/`h`/`l`/arrows/`Enter`/`Space`/`Esc` plus `Tab`/`Shift+Tab` cycling adjacent panels in the same bar section.
4. **Fullscreen HUD Overlay Hosting** (requested by `.luau` extensions via `shell.ui`):
   - Fullscreen click-through / dynamic-`OverlayInput::Regions` overlay support (for `key-visualizer`).

**Acceptance criteria:**
- Bar tooltips render unclipped below the 26px bar with 400ms / 0ms warm-handoff; opening any panel closes other panels or the Start Menu and handles keyboard + single-click bar switching seamlessly.

---

### WI-05: Async Service Runtime (`tokio` / `zbus` / `inotify`) & Selective Wakeup
**Current gap:** `crates/runeshell-services/src/lib.rs` spawns ad-hoc `std::thread::sleep` polling threads, lacks D-Bus, and wakes every mounted surface on every 1s tick.

**Requirements:**
1. **Shared background runtime**: Dedicated `tokio` pool inside `ServiceHub` hosting shared Session + System `zbus` connections, `notify` (`inotify`) watchers, HTTP (`reqwest`/`rustls` or `ureq`), and async Unix/TCP sockets — keeping the Rune UI thread 100% non-blocking.
2. **Coalesced Hyprland pipeline**: Subscribe to `workspacev2`, `moveworkspacev2`, `changeworkspaceid`, `focusedmon`, `activewindow`, `openwindow`, `closewindow`, `windowtitle`, `fullscreen`, `activespecial`, `activelayout`, `screencast`, `configreloaded`, `monitoradded`, `monitorremoved`; debounce bursts (16–30ms) and expose zero-fork `clients()`, `focus_window(addr)`, `devices()`, `get_option(key)`, `switch_xkb_layout(...)`, and `eval(...)`.
3. **Topic-scoped event fan-out & selective surface invalidation**: Only notify `.luau` extensions subscribed to a changed topic (e.g. `clock.minute`, `hyprland.workspaces`, `mpris.changed`), and only wake/redraw visible Rune overlays whose rendered `ViewNode` trees actually changed.

**Acceptance criteria:**
- Idle CPU usage is near 0% (no 250ms/400ms/500ms busy-poll loops); hidden panels never redraw on background ticks.

---

### WI-06: Luau Extension Runtime (`crates/runeshell-luau`), Declarative `ViewNode` IR & Host API
**Goal:** Build the reusable, sandboxed, hot-reloadable `.luau` extension platform that powers all 15 active bar widgets, popups, panels, and custom HUD overlays.

**Requirements:**
1. **Luau VM & Extension Lifecycle (`crates/runeshell-luau`)**:
   - Embed Luau via `mlua` (`features = ["luau", "vendored", "serialize", "send"]`), keeping 100% safe Rust (`unsafe_code = "deny"`).
   - **Discovery & precedence**: Load user extensions from `~/.config/runeshell/extensions/<id>/` overriding bundled defaults shipped in `extensions/<id>/` (or embedded via `include_dir!`).
   - **Extension layout**:
     - `manifest.toml`: `id`, `name`, `version`, `description`, `entry = "init.luau"`, `kinds = ["bar-widget", "panel", "overlay"]`, `capabilities = ["hyprland", "http", "socket.tcp", ...]`, `defaults` table, and declarative **`settings_schema`** (typed fields: `bool`, `int`/`float` with range/step/unit, `enum`, `string`, `string_list`, `object_list` — automatically rendered by the Unified Settings window in `WI-08`!).
     - `init.luau` (`--!strict`) + optional sibling modules (`model.luau`, `panel.luau`, `protocol.luau`, `assets/*.json`).
   - **Lifecycle hooks exported by each extension**:
     - `init(ctx)` — initialize state, read inline config (`ctx.config`), register subscriptions (`shell.on(...)`), timers, file watches, and IPC commands (`shell.ipc.register(...)`).
     - `render_bar(state, monitor_ctx) -> ViewNode?` — per-monitor bar element (`nil` hides the widget cleanly).
     - `render_panel(state, panel_ctx) -> ViewNode?` — `PopupCard` or `KeyboardPanel` body (lazy: only evaluated while open).
     - `render_overlay(state, overlay_ctx) -> ViewNode?` — optional fullscreen HUD (`key-visualizer`).
     - `on_action(state, action_id, payload)` — handles UI callbacks (clicks, wheel, slider change/commit, text input, drag, key events).
     - `on_config_changed(state, new_config)` & `destroy(state)`.
   - **Sandboxing, safety & hot-reload**:
     - Per-extension Luau environment (isolated globals, `require` sandboxed to extension dir + shared `std` modules).
     - Instruction interrupt guard (50ms budget per turn) + `pcall` error boundary: a faulty extension logs a Luau traceback (also surfaced in Settings → Extensions diagnostics) and renders an isolated urgent error chip rather than crashing `runeshell`.
     - `inotify` watcher on extension `.luau` files: hot-reloads modified extensions in <5ms.
2. **Declarative `ViewNode` IR → Rune / `strata-kit` Bridge**:
   - Define a fast Rust `ViewNode` enum lowered from Luau `ui.*` constructors and cached per extension surface:
     - **Layout**: `ui.row`, `ui.col`, `ui.stack`, `ui.spacer`, `ui.scroll`, `ui.grid`, `ui.box` (padding, gap, alignment, sizing, clip, opacity, border, fill, radius, theme color tokens like `"bar.fg"`, `"accent"`, `"urgent"`, `"popup.bg"` or `#rrggbb[aa]`).
     - **Bar & Display**: `ui.bar_icon_button` (optical glyph/SVG centering, `iconSlot`/`statusSlot`, active indicator), `ui.text`, `ui.icon` (Nerd Font / `omarchy` glyph or Lucide/Catppuccin/custom SVG), `ui.marquee` (smart-paused scrolling text), `ui.image` (file/cached-HTTP/pixmap handle with optional symbolic tinting), `ui.dot` (circle/badge with border & animated color).
     - **Interactive Panel Primitives** (styled with `strata-kit` + Omarchy `Ui/` tokens): `ui.button`, `ui.toggle`, `ui.slider` (live throttled `on_change` + `on_commit` + ticks), `ui.dropdown`, `ui.segmented`, `ui.text_field` (optional password mask), `ui.number_field`, `ui.progress` (with optional tick marker & pulse), `ui.panel_hero`, `ui.section_header`, `ui.separator`, `ui.menu_row`.
     - **2D Vector Canvas**: `ui.canvas { width, height, draw = { { "arc", ... }, { "rect", ... }, { "line", ... }, { "poly", ... }, { "text", ... } } }` → lowered directly to Rune `El::canvas(Shape)` (used by `elsewhen` 3D globe & `DaylightStrip`, `monitor` drag layout map, and `power` 24h chart).
     - **Events & Anchoring**: `tooltip`, `on_press`, `on_secondary_press`, `on_middle_press`, `on_double_press`, `on_wheel` (with touchpad step accumulator), `on_hover_change`, `on_drag`, `on_key`, `hit_region = true` (for `OverlayInput::Regions`).
3. **Typed Host Capability Modules (`shell.*`)**:
   - `shell.config`, `shell.theme`, `shell.ui`, `shell.ipc`, `shell.timer` (including epoch-aligned `wall_clock`), `shell.fs` (`read`/`write_atomic`/`watch`/XDG paths), `shell.process` (`run` with stdin/timeout, `spawn_detached`, `watch_lines`), `shell.http` (`get`, `download_cached`), `shell.socket` (`tcp_connect` / `unix_connect` with Luau `buffer` binary support), `shell.clipboard`, `shell.tz` (IANA timezone/offset/astronomy helpers).
   - Desktop/System Service Bindings (backed by `WI-05`): `shell.hyprland`, `shell.launcher`, `shell.hokum`, `shell.tray`, `shell.mpris`, `shell.network`, `shell.upower`, `shell.power_profiles`, `shell.pipewire`, `shell.idle`, `shell.fcitx5`.
4. **Type Definitions & Tooling**:
   - Maintain `types/runeshell.d.luau` with complete strict Luau type definitions for `shell.*` and `ui.*`.
   - Add `mise run luau-check` running `luau-analyze` against all `extensions/**/*.luau` plus headless Rust tests invoking every extension's `init`, `render_*`, and `on_action`.

**Acceptance criteria:**
- A `.luau` widget hot-reloads in <5ms on save, renders styled `strata-kit` elements in the bar and a `KeyboardPanel`, passes `luau-analyze --strict`, and safely isolates Luau runtime errors.

---

### WI-07: Embed `../startmenu-concept` Directly In-Process + `.luau` Bar Trigger
**Goal:** Eliminate the separate `omarchy-startmenu` daemon process, duplicate `wgpu`/Rune GPU context, duplicate Wayland/theme/Hyprland watchers, and Unix socket hop by hosting `startmenu-concept` directly inside `runeshell`'s single `App<()>`, while implementing its bar button as a `.luau` extension.

**Pin alignment:** Both `/home/wmfeht/dev/runeshell/Cargo.toml` and `/home/wmfeht/dev/startmenu-concept/Cargo.toml` are already pinned in 100% lockstep (`edition = "2024"`, `rust-version = "1.99.1"`, `rune`/`rune-kit` rev `657ec3e90ec15812630dc2107ba9dc0866eae9e1`, `wgpu 30.0.1`, `strata-kit = { path = "../strata/crates/strata-kit" }`, identical `[patch.crates-io]` and lints).

**Implementation breakdown:**
1. **Workspace & dependency integration**:
   - Add `toml = "1.1"` and enable `serde_json = { version = "1.0", features = ["preserve_order"] }` in `/home/wmfeht/dev/runeshell/Cargo.toml` (verify workspace tests don't assume sorted `BTreeMap` keys under `IndexMap`).
   - Phase 1: Reference `startmenu-omarchy`, `startmenu-style`, and `startmenu-app` via sibling path deps (`../startmenu-concept/crates/*`) so `startmenu-concept` stays independently buildable during transition; Phase 2 optionally merges crates directly into `runeshell/crates/`.
2. **Heterogeneous typed overlay mounting on `ShellHost`'s single `App<()>`**:
   - Mount `OverlaySpec<MenuState>` directly on `ShellHost`'s `App<()>` (no rewrite of `startmenu-app/src/view.rs`'s ~2,156 LOC).
   - Extend `startmenu-app::state::HostKind` with `Embedded { overlay, visible, callbacks: EmbeddedCallbacks, external_theme_sync, manage_global_fonts }` and expose `startmenu_app::mount_overlay(&mut App<()>, EmbeddedLauncherConfig) -> LauncherOverlayHandle` (namespace `"omarchy-startmenu"`, `OverlayPlacement::FullScreen`, `OverlayLevel::AboveStatus`, `KeyPolicy::Exclusive`, `OverlayInput::All`, `prewarm: true`, `.modifier_keys()`, `.on_key`, `.poll`).
   - Generalize `ShellController::surfaces` (`MountedSurfaceKind::Component` | `MountedSurfaceKind::Launcher`) so `list`, `status`, `show`, `hide`, `toggle`, `reload`, and `quit` manage `"launcher"` uniformly.
3. **Eliminate duplicate background work & process forks**:
   - Push `LiveOmarchyDisk` + `LiveHyprlandBorder` from `ServiceHub` (`WI-05`) into `LauncherOverlayHandle::apply_shell_theme(...)` on theme/`configreloaded` changes; disable `MenuState`'s 250ms polling thread (`external_theme_sync: true`).
   - Feed `HyprlandClient::clients()` directly into `MenuState` and route window activation through `EmbeddedCallbacks::on_focus_window` → `HyprlandClient::focus_window(addr)` (zero `hyprctl`/`bash` forks).
   - Keep `$XDG_CONFIG_HOME/omarchy-startmenu/{pins.toml,settings.toml}` untouched for lossless migration.
4. **Font stack, focus exclusivity & visual coordination**:
   - **Global font safety**: In Rune `657ec3e`, `tx.set_font_families` is process-wide. Unify font settings via the Unified Settings Window (`WI-08`) or set `manage_global_fonts: false` and use explicit `Family::Named` on `startmenu-style::Look`.
   - **Mutual exclusion & z-order**: Opening `"launcher"` closes any open `.luau` `PopupCard`/`KeyboardPanel` first; opening any bar panel closes `"launcher"` first (`release_keys(); hide()`). Never remap `StatusBar` while `launcher` is visible.
   - **Dynamic top inset**: Replace hardcoded `.pt(36.0)` in `startmenu-app/src/view.rs` with a live `top_inset` synced to `StatusBar` height + `gaps_out` (`26 + gaps_out`), keeping `Omacast` centered.
   - **Preserve launcher UX**: Retain `xdg_activation_v1` token handoff before hide, Shift-hold multi-launch, scrim click-to-dismiss, `Alt+1..0` pin hotkeys, right-click context menu, multi-monitor active-output mapping (`output = None` recreated on `show()`), and in-process Settings `WindowHandle` cleanup on daemon quit.
5. **`.luau` Bar Button (`extensions/startmenu/init.luau`) & IPC/Cleanup**:
   - Expose `shell.launcher.{toggle, summon, close, settings, is_visible, on_visibility_change}` to Luau.
   - Implement `extensions/startmenu/init.luau` (~25 lines): renders `\u{e900}` in `"omarchy"` font (`iconSlot = 27px`), highlights while `shell.launcher.is_visible()`, Left click → `shell.launcher.toggle("root")`, Right click → `shell.process.spawn_detached({"xdg-terminal-exec"})`.
   - Unify IPC on `runeshell.sock` (`toggle launcher`, `call shell toggle-launcher [route]`, `call shell settings [page]`, `call launcher <summon|toggle|close|refresh|pin|unpin|settings>`), ship a thin `omarchy-startmenu` CLI shim (plus optional `--compat-startmenu-socket`), and remove `LauncherClient`, `runeshell-launcher-watch`, `omarchy-startmenu.service`, and the second daemon launch in `scripts/hyprland-dev.sh` / `dev/hyprland/hyprland-dev.conf`.

**Acceptance criteria:**
- Single `runeshell daemon` process hosts both the bar and Start Menu/Omacast; clicking the `.luau` Omarchy icon or pressing `Super+Space` opens Start Menu in <5ms warm on the focused monitor; right-click launches `xdg-terminal-exec`.

---

### WI-08: Unified Interactive Shell Settings Window (Expanding `startmenu-app/src/settings/`)
**Goal:** Evolve `startmenu-app`'s existing Strata-modeled Settings window (`940×720` left-rail + live global search bar + reusable `controls.rs` cards, switches, choice menus, sliders, number fields, and font picker in `../startmenu-concept/crates/startmenu-app/src/settings/`) into the **single interactive Settings UI for all configurable features of `runeshell`** — bar, theme/typography, launcher, every `.luau` extension, and system integrations — applying every change live with zero restarts.

**Architecture & Live Wiring:**
- Extend `SettingsState` (currently owning `LauncherSettings` + `SettingsChangedHook` with only `SettingsPage::{Appearance, About}`) to accept a unified **`ShellSettingsBridge`** (`Arc<dyn ShellSettingsHost + Send + Sync>`):
  - Reads/mutates unified `LauncherSettings` (`settings.toml`), `ShellConfig` (`shell.json`), `ShellStyleOverrides` (`shell.toml`), and per-extension state (`key-visualizer.{json,paused}`, `weather.json`).
  - Exposes live extension metadata from `runeshell-luau` (`manifest.toml` `settings_schema`, load status, error traceback, hot-reload trigger).
  - Applies every edit immediately into `ShellController` + `ServiceHub` + `LauncherOverlayHandle` + active `.luau` extensions via `on_config_changed` and persists atomically to disk.
- Keep global `search_query` filtering working across **all pages** (typing e.g. `"memento"`, `"themeSync"`, `"clock"`, `"border"`, `"idle"`, `"marquee"`, or `"tray"` highlights matching sections/pages immediately).
- Accessible from Start Menu (`Ctrl+,` or Settings footer button), `runeshell ipc call shell settings [page]`, and right-clicking empty bar space ("Shell Settings…").

**Expanded `SettingsPage` Navigation Rail:**
1. **`Appearance`** *(existing + expanded to shell-wide tokens)*:
   - **Theme**: Omarchy Live vs Bundled Strata library (with existing All/Light/Dark filter + search), live Omarchy variant, and Hokum `runeshell.kdl` theme sync toggle.
   - **Typography**: Existing `FontPickerState` (interface/bar font family) + `shell.toml` `[font] base-size` (`9`–`20px` discrete stops, mirroring `omarchy-display-text-size` live scaling).
   - **Shape & Borders**: Corner roundness (or "Mirror Hyprland `decoration:rounding`"), per-surface `shell.toml` border widths (`hyprland.active-border-width`, `popups`, `tooltip`, `launcher`, `menu`).
   - **Transparency & Effects**: Existing `bg_transparency`, `raised_transparency`, `unfocused_multiplier`, file icons (`Catppuccin`/`Lucide`), `element_glow`, and reduce-motion override (or mirror Hyprland `animations:enabled`).
2. **`Bar`** *(NEW)*:
   - **Placement & Chrome**: Edge position (`Top` / `Bottom` / `Left` / `Right`), docked vs floating mode + floating X/Y margins, background style (`Opaque` / `Glassy` / `Transparent`), horizontal/vertical bar height & `scale-with-font`, bar visibility toggle (`bar-off`), fullscreen click passthrough toggle, display notch/cutout adaptation toggle.
   - **Interactive 5-Zone + Tray Drawer Layout Builder**: Visual editor listing `Left`, `Center Begin`, `Center`, `Center End`, `Right`, and `Tray Drawer`:
     - Add any installed `.luau` widget to a zone, remove widgets, reorder within a zone (`↑`/`↓` or drag), move a widget to another zone, and click a gear icon on any placed widget to jump straight to its settings in the `Widgets & Extensions` page.
3. **`Launcher`** *(NEW)*:
   - Start Menu layout (`StartMenu` vs `Omacast`), `PinnedLayout`, Start Menu top-inset mode (`Auto from bar` vs custom px), pinned apps manager (inspect/reorder/unpin `pins.toml`), dynamic providers toggles (`Desktop Apps`, `Recent Files`, `Open Windows`, `Fonts`/`Power`/`Kernels`/`Languages`), `omarchy-menu.jsonc` / extensions live reload button.
4. **`Widgets & Extensions`** *(NEW — Schema-Driven `.luau` Settings Engine)*:
   - Master list of all bundled and user (`~/.config/runeshell/extensions/`) `.luau` extensions with enable/disable toggle, status badge (`Active` / `Hidden` / `Error` with expandable Luau traceback), `"Reload"` button, and `"Open Folder"` shortcut.
   - **Generic Schema Renderer**: Automatically generates native `controls.rs` UI (`switch_row`, `segmented_toggles`, `choice_menu`, `slider_field_el`, `number_field_el`, text/list/table editors) from each extension's `manifest.toml` `settings_schema`, giving full interactive configuration for every extension out of the box:
     - **`clock`**: Primary `format`, `formatAlt`, `verticalFormat`, `verticalFormatAlt`, `weekStartDay` (`Monday`/`Sunday`), Memento Mori `birthYear` & `lifeExpectancy`.
     - **`indicators`**: `alwaysShow` toggle, drag/button reorder & per-indicator visibility toggles across all 8 indicators (`PasswordlessSudo`, `PasswordlessLogin`, `ScreenRecording`, `RemoteSession`, `Reminder`, `NightLight`, `Dnd`, `StayAwake`).
     - **`weather`**: Units (`Auto`/`Metric`/`Imperial`), `refreshMinutes`, saved city/coordinates editor & `"Use Auto-Location"` reset.
     - **`elsewhen`**: Interactive `cities` editor (add via search/timezone picker, remove, reorder, manage `@github` People tags), `"Here"` home city, `hour24`, `offsetMode` (`Relative`/`UTC`), `units` (`°C`/`°F`), `globeEnabled`, `smoothMotion`.
     - **`tray`**: Interactive `pinned` (e.g. `hokum`) and `hidden` tray app lists populated from live SNI items + Omarchy-owned duplicate filter toggles.
     - **`media`**: Marquee enabled, `maxLabelWidth`, preferred/ignored MPRIS players.
     - **`power`**: `showPercentage` toggle, AC & battery default power profiles, charge-limit threshold preferences.
     - **`omargb`**: `themeSync` (`Follow theme accent`), `vividAccent`, `autoStartServer`, `host`, `port`, and `"Clear stealth blackout map"` button.
     - **`key-visualizer`**: Show keys (`key-visualizer.paused`), `comboMode`, `mode` (`All keys`/`Bindings`), `position` (6 presets), `margin`, `offsetX`/`offsetY`, `lingerMs`, `historyCount`.
   - Any custom third-party `.luau` extension added by the user automatically appears here with zero Rust changes!
5. **`System & Integrations`** *(NEW)*:
   - **Idle & Power**: `idle.screensaver` (default `150s`) and `idle.lock` (default `300s`) sliders/number fields synced to `shell.json`.
   - **Multi-Monitor Workspaces**: Read-only/editable view of `~/.local/state/omarchy/monitors/workspaces` monitor→block assignments.
   - **IPC & Compatibility**: Toggle optional `--compat-startmenu-socket`, view active `runeshell.sock` path & registered IPC targets, Hokum integration status & test notification trigger.
6. **`About & Diagnostics`** *(existing + expanded)*:
   - `runeshell` / Rune / Strata / Luau VM versions, live config paths (`shell.json`, `shell.toml`, `settings.toml`, `pins.toml`, extensions dir), per-extension memory/render timing stats, `"Reload All Extensions & Config"`, and `"Reset Page to Defaults"`.

**Acceptance criteria:**
- Every configurable option across `shell.json`, `shell.toml`, `settings.toml`, `key-visualizer.json`, and all bundled `.luau` extensions can be viewed, searched, edited, and persisted interactively inside the Settings window with immediate live preview on the bar and launcher.
- Adding a new field to any `.luau` extension's `manifest.toml` `settings_schema` renders a live working Strata control in `Widgets & Extensions` automatically.

---

## Phase 2 — Core Built-In `.luau` Bar Extensions

### WI-09: Workspaces (`extensions/workspaces/init.luau`)
- **Rust host capabilities**: `shell.hyprland` (`workspaces`, `monitors`, `dispatch`, `on_event`), `shell.fs.watch` (`~/.local/state/omarchy/monitors/workspaces`), `shell.process.run` (for `omarchy-hyprland-workspace-layout-current` / `toggle`).
- **`.luau` extension**:
  - Parses tab-delimited `<block>\t<connector>` monitor workspace map; renders each monitor's slots `1..=5` (`base+1..base+5`) + occupied `6..=10` + guest workspaces (`6px` separator) in `20px × barSize` slots (`1px` spacing).
  - Active workspace shows layout glyph: `󱓻` (`dwindle`), `󰝥` (`scrolling`), `󰔶` (`floating`), cached per workspace and invalidated on `configreloaded`/`workspacev2`/`moveworkspacev2`/`changeworkspaceid` + `omarchy.workspaces refresh` IPC.
  - Inactive workspaces show `"1"`–`"9"`/`"0"` at opacity `1.0` (occupied) or `0.5` (empty).
  - Click inactive focuses workspace (`o.workspaces.focus(<slot>, "<monitor>")` or guest `hl.dsp.focus`); click active cycles layout; scroll wheel steps displayed workspaces (clamped, no wrap).

---

### WI-10: Clock & Calendar Panel (`extensions/clock/init.luau`)
- **Rust host capabilities**: `shell.timer.wall_clock(step_ms)` (epoch-aligned 60s default, 1s only when format has unquoted `s`), `shell.config.update_self`, `shell.ui.toggle_panel`, `shell.ipc.register("omarchy.clock")`.
- **`.luau` extension**:
  - Formats localized date/time with ISO-8601 week (`ww`), honoring `format` (`"dddd HH:mm"`), `formatAlt` (`"d MMMM 'W'ww yyyy"`), and `verticalFormat` (`"HH\nmm"`).
  - **Bar interactions**: Left click toggles `560px` Calendar `KeyboardPanel`; Right click cycles format ring (10 horizontal / 4 vertical presets + configured formats) and persists to `shell.json`; Middle click runs `omarchy-menu-timezone`; Tooltip `"Toggle clock format"`.
  - **Calendar panel (`panel.luau`)**: Hero (`48px` `󰃭` + `52px` today date, click jumps back to today), Year progress bar (`(dayOfYear - 1) / daysInYear`), double-click **Memento Mori** inline `Born` / `Live to` editor + `Life` progress bar (`birthYear`/`lifeExpectancy`), fixed 6×7 month grid with ISO week column (`"W"` click toggles Monday/Sunday `weekStartDay`), today `1px` outline, Prev/Next month buttons, wheel month stepping, and keyboard (`h`/`l`/`[`/`]`, `j`/`k`/`{`/`}`, `t`/`Enter`, `w`, `Esc`, `Tab`).

---

### WI-11: System Tray (`extensions/tray/init.luau` + Rust SNI/DBusMenu Service)
- **Rust host capabilities (`runeshell-services::tray` → `shell.tray`)**:
  - Hosts `org.kde.StatusNotifierWatcher` + `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu` over `zbus`.
  - Resolves XDG icon-theme SVGs/PNGs (`IconThemePath`, HiDPI) and raw ARGB32 `IconPixmap` blobs into image handles, tagging freedesktop `*-symbolic` icons for automatic `bar.fg` tinting.
  - Exposes `items()`, `activate(id, x, y)`, `secondary_activate(id, x, y)`, `scroll(id, delta)`, `open_dbusmenu(id)` (recursive menu tree), `click_menu_item(id, menu_id)`, `context_menu_fallback(id, x, y)` (for Wine / non-DBusMenu items).
- **`.luau` extension**:
  - Filters `Status.Passive` and Omarchy-owned items (`localsend`, etc.), splitting remaining items into `pinned` (`["hokum"]`), `hidden` (`[]`), and drawer items + `layout.tray` embedded widgets.
  - Renders pinned items (`27px` slots, `12px` icons) + collapsible hover-animated `<`/`>` chevron drawer (`200ms` open / `135ms` close, staying open during popups/drags).
  - Item clicks: Left `activate` (or menu if `onlyMenu`; double-click re-activates `wine-*`), Right DBusMenu `PopupCard` (`232×420 max`, in-popup submenu drill-down stack with `‹` back header & 250ms settle guard), Middle `secondary_activate`, Wheel `scroll`, Hover tooltip (`tooltipTitle || title || id`).
  - Chevron Left/Right click opens **Manage Tray** `PopupCard` (`300×420 max`) with Hide/Show (`\uf06e`) and Pin/Unpin (`\uf08d`) toggles persisted via `shell.config.update_self`.

---

### WI-12: Media Player (`extensions/media/init.luau` + Rust MPRIS2 Service)
- **Rust host capabilities (`runeshell-services::media` → `shell.mpris`)**:
  - Watches `org.mpris.MediaPlayer2.*` via `zbus` + matches PipeWire active audio output streams to prioritize active players over proxies (`playerctld`); exposes `players()`, `active()`, `select(key)`, `play_pause()`, `next()`, `previous()`, `play()`, `pause()`, and cached album-art image handles.
- **`.luau` extension**:
  - Hidden when no player has title/artist; renders `󰏤`/`󰐊` (dimmed when paused) + `ui.marquee` (`<title> · <artist>`, max `180px`, pauses scroll automatically when paused/occluded/fullscreen/vertical/reduceMotion).
  - Left = `playPause`, Right = `320px` Media `PopupCard` (`64×64` lazy album art / `󰝚`, title/artist/album, LTR-locked `󰒮`/`󰏤`/`󰐊`/`󰒭` transport respecting `canGo*`, multi-player source list when `> 1`), Middle = `next`, Wheel = prev/next, Tooltip = `<title> — <artist>`.
  - Registers `media` IPC target (`status`, `playPause`, `next`, `previous`, `sourceNext`, `sourcePrevious`, `sourceSwitch`, etc.).

---

### WI-13: Status Indicators Cluster (`extensions/indicators/*.luau` — All 8 Indicators)
- **Rust host capabilities**: `shell.hokum` (DND watch/toggle), `shell.idle` (Wayland `zwp_idle_inhibit_manager_v1` / `org.freedesktop.ScreenSaver` + `~/.local/state/omarchy/indicators/stay-awake`), `shell.pipewire` (live peak dBFS monitor for mic linked to `gpu-screen-recorder`/`wf-recorder`), `shell.hyprland` (`screencast` event + `hyprsunset` / rule dispatch), `shell.process`.
- **`.luau` extension (`init.luau` container + 8 modular indicator files)**:
  - Two-block hover-reveal container: active indicators at opacity `1.0` (`statusSlot = 21px`); inactive `revealWhenInactive` indicators collapsed (`0px`) until hover (revealing at `0.45` with `120ms` collapse hysteresis, or always visible if `alwaysShow: true` / inside `layout.tray`). Registers `omarchy.indicators` IPC `refresh()`.
  - **8 sub-modules** (respecting `items` order in `shell.json`):
    1. `passwordless_sudo.luau` (`󰟵`, urgent, active-only): `omarchy-sudo-passwordless --active` / `--disable`.
    2. `passwordless_login.luau` (``, urgent, active-only): `omarchy-setup-security-passwordless-login --active` / disable in floating terminal.
    3. `screen_recording.luau` (`󰻂`, revealable): `omarchy-capture-screenrecording --status` / `--stop-recording` / capture trigger + live pulsing mic-level circle (`-45..-15 dBFS`) from `shell.pipewire`.
    4. `remote_session.luau` (`󰢹`, urgent, active-only, non-clickable): `gliff-server` + `SSH_CONNECTION` peer IPs + `no_screen_share = false` rule on `screencast` event.
    5. `reminder.luau` (`󰢌`, revealable): `omarchy-reminder show --json` / `show` / `-i`.
    6. `night_light.luau` (`󰔎`, revealable): `hyprctl hyprsunset temperature` (`4000K` vs `6500K` + `identity`, auto-starting `hyprsunset`) + `nightlight` IPC.
    7. `dnd.luau` (`󰂛`, revealable): Wired directly to `shell.hokum` DND (since `omarchy.notifications` is disabled on your system).
    8. `stay_awake.luau` (`` coffee mug in screenshot, revealable): Wired to `shell.idle` + `idle` IPC.

---

### WI-14: System Update Indicator (`extensions/system-update/init.luau`)
- **Rust host capabilities**: `shell.process.run`, `shell.timer.every_ms(21_600_000)`, `shell.network.on_connectivity`, `shell.ipc.register("omarchy.system-update")`.
- **`.luau` extension (~45 LOC)**: Runs `omarchy-update-available` on startup, every 6h, on connectivity `Full`, and on IPC `refresh`/`clear`; hides when up to date; renders `` (`statusSlot = 21px`, tooltip `"Pending updates"`); click runs `omarchy-launch-floating-terminal-with-presentation omarchy-update`.

---

### WI-15: Keyboard Layout & Fcitx5 IM (`extensions/keyboard-layout/init.luau`)
- **Rust host capabilities**: `shell.hyprland` (`devices()`, `on_event("activelayout"|"configreloaded")`, `switch_xkb_layout`), `shell.fcitx5` (`org.fcitx.Fcitx5` D-Bus watcher + `~/.config/fcitx5/profile` + `cycle()`), `shell.process.run` (lazy one-shot `xkbcli list --load-exotic`).
- **`.luau` extension**: Filters virtual/ACPI keyboards, auto-hides on single-layout/single-IM setups, renders compact uppercase 2–3 char code (`EN`, `DE`) or IME glyph (`あ`/`한`/`拼`/`注`/`倉`), Left click cycles IM or XKB layout, Right/Middle cycles XKB layout, Tooltip shows full name + `· Super + I`.

---

## Phase 3 — System Control Panel `.luau` Extensions

### WI-16: Weather Widget & Forecast Panel (`extensions/weather/init.luau`)
- **Rust host capabilities**: `shell.http.get`, `shell.fs.watch` (`~/.local/state/omarchy/settings/weather.json`), `shell.network.on_connectivity`, `shell.timer`, `shell.process`.
- **`.luau` extension**:
  - Auto-locates via `https://geo.omarchy.org/` if `weather.json` empty; fetches Open-Meteo current + 4-day forecast (falling back to `wttr.in`), refreshes every `refreshMinutes` (15m) + connectivity `Full` + 3× 2.5s retry; resolves imperial/metric from config/country/locale.
  - Bar (`statusSlot = 21px`): day/night WMO Nerd Font icon (hidden until loaded); Left toggles `480px` `KeyboardPanel`; Right sends `omarchy-notification-send "$(omarchy-weather-status)"`; Middle forces refresh.
  - Panel: Hero (`64px` icon + `56px` bold temp + clickable ` LOCATION` + Feels/Wind/Humidity), inline `Enter`/click location editor with 300ms debounced Open-Meteo geocoding autocomplete + auto-reset (`󰆤`), 3-day future forecast row, and `omarchy.weather` IPC.

---

### WI-17: World Clock & Interactive 3D Globe (`extensions/elsewhen/*.luau`)
- **Rust host capabilities**: `shell.tz` (native Rust IANA timezone offsets/transitions, `zone1970.tab` coordinates, `list_zones`), `shell.http` (Open-Meteo batch weather 20m TTL, GitHub profiles + 7-day cached 96px avatars), `shell.process` (`sudo -n timedatectl set-timezone`), `ui.canvas`.
- **`.luau` extension (`init.luau`, `sun.luau`, `globe.luau`, `greetings.luau`, `assets/{world,cities}.json`)**:
  - Bar (`statusSlot = 21px`, `󰇧`): Left toggles `340×680 max` `KeyboardPanel`; Right/Middle refreshes; Tooltip `"World Clock"`.
  - Panel: Arched local time + `"Where are you?"` timezone setter, `"World [MiniGlobe] Clock"` header (clicking `MiniGlobe` enters Globe Mode, Shift-click 3× slow-mo), city cards for your 5 configured cities (`Chicago`, `Sao Paulo`, `London`, `Dubai`, `Tokyo`) with time-phase shading, live Open-Meteo temp (`°C`/`°F` click), GitHub avatar People row, hover-morphing localized greeting, clickable 12/24h & relative/UTC offset, drag-to-reorder, hover Edit People (`󰀔`)/Remove (`×`), draggable 24h astronomical `DaylightStrip` scrubbing all cities simultaneously (2.5s snap-back), and city search (IANA + aliases + Open-Meteo geocoding).
  - **3D Orthographic Globe (`globe.luau` via `ui.canvas`)**: Renders `world.json` coastlines, live solar day/night terminator, graticule, decluttered city markers, drag-with-momentum spin/tilt, click-to-fly, `"Jump to city"`, full keyboard nav (`j`/`k`/`h`/`l`/`Space`/`a`/`w`/`p`/`Delete`/`t`/`Alt+T`/`r`/`Esc`), and `omarchy.elsewhen` IPC.

---

### WI-18: Network Status & Management (`extensions/network/init.luau` + Rust NM Service)
- **Rust host capabilities (`runeshell-services::network` → `shell.network`)**:
  - Async `zbus` NetworkManager client (devices, Wi-Fi APs, active connections, radio toggle, connectivity, scan) + `/sys/class/net/<iface>/statistics/{rx,tx}_bytes` + ping/loss probe + secure stdin password helper (`omarchy-network-wifi` `--password-stdin`) + `omarchy-network-band` / `omarchy-dns` / `omarchy-network-captive-portal`.
- **`.luau` extension**:
  - Bar (`iconSlot = 27px`): Ethernet (`󰈀`/`󰈂`, preferred over Wi-Fi), 5-tier Wi-Fi (`󰤯`..`󰤨`/`󰤩`), Disconnected (`󰤮`); urgent color + restricted tooltip after 3s settle; click toggles `380px` `KeyboardPanel` & scans.
  - Panel: Hero (status icon, SSID/Ethernet speed, cycling status phrases, Wi-Fi QR `󰐲`, Speed Test `󰓅`, Wi-Fi radio switch), urgent Captive Portal button, 1.5s 4-col Live Stats Grid (ping, packet loss, RX/TX rates & totals, click-to-copy IP/gateway), Wi-Fi Band `Automatic` + `2.4`/`5`/`6ghz` pills, DNS pills (`DHCP`/`Cloudflare`/`Google`/`Custom`, region-aware `AliDNS`), scrollable `KNOWN`/`OTHER` Wi-Fi list with Forget (`󰅙`) and inline WPA/EAP passphrase prompt (show/hide eye `󰈈`/`󰈉`), keyboard nav, and `omarchy.network` IPC.

---

### WI-19: Monitor & Display Arrangement (`extensions/monitor/init.luau`)
- **Rust host capabilities**: `shell.hyprland` (`monitors`, `on_event`), `shell.process` (serialized command queue for `omarchy-monitor-state`, `omarchy-brightness-display`, `omarchy-display-text-size`, `omarchy-hyprland-monitor-{scaling,resolution,internal-mirror,rotate,layout}`), `ui.canvas`.
- **`.luau` extension**:
  - Bar (`iconSlot = 27px`): `󰍹` (single) / `󰍺` (multi-monitor); click toggles `380×860 max` `KeyboardPanel`; **Scroll wheel** adjusts focused display brightness `±5%`.
  - Panel: Hero (`󰌢`/`󰍹`, EDID title, `<W>×<H> · <Hz> · <ppi>`, multi-display switcher), `180ms`-debounced Brightness slider (no immediate post-write re-read to prevent bounce-to-zero), 7-stop session Text Size slider (`[9,10,11,12,14,16,20]px`), exact Hyprland fractional Scale pills, Resolution (`1080p`..`8K`) & Refresh Rate pills, `Mirror`/`Extend` toggle, and interactive **`ui.canvas` drag-to-arrange monitor layout map** with `Ctrl+h/j/k/l` snapping and Right-click/`r` quarter-turn Rotation menu (`0°`/`90°`/`180°`/`270°`).

---

### WI-20: Conditional Hardware Extensions — Power (`extensions/power/`) & Shure MV7+ (`extensions/mv7plus/`)
- **Part A — `extensions/power/init.luau`**:
  - **Rust host**: `shell.upower` (`org.freedesktop.UPower` `DisplayDevice`, `onBattery`, charge threshold) + `shell.power_profiles` (`net.hadess.PowerProfiles`).
  - **`.luau` extension**: Auto-hides (`return nil`) when `!is_present` (desktops); records 30s samples to `~/.local/state/omarchy/battery/usage.json`; triggers low-battery hook (`<= 10%`) & per-source AC/battery profile switching; bar renders 10-level glyph + right-click `showPercentage` toggle; `380px` `KeyboardPanel` with pulsing charge bar + charge-limit tick, Wh/health/rate/sleep-S0ix (`<80%` yellow warning) stats, `ui.canvas` 24h hourly usage chart with 0ms hover tooltips, charge-limit & `"Top up to 100% once"` switches, and Power Profile picker (`Power-saver`/`Balanced`/`Performance`).
- **Part B — `extensions/mv7plus/init.luau`**:
  - **Rust host**: `shell.pipewire` node watcher (hotplug detection for `"shure_mv7"` / `"mv7+"` with zero polling when absent) + `shell.process.run` (`omarchy-audio-mv7plus --json ...`, serialized/coalesced writes).
  - **`.luau` extension**: Auto-hides when disconnected; bar shows `` / `` (Left toggles `380×840 max` `KeyboardPanel`, Right/Middle optimistically toggles mute, Tooltip `"Muted"` / `"Auto Level"` / `"Manual · <gain> dB"`); panel provides Live/Mute switch (with udev rule hint on permission error), `Auto`/`Manual`, Gain (`0–36 dB`), Tone (`-100..+100`), HPF (`Off`/`75`/`150Hz`), Denoiser, Popper Stopper, Limiter, Compressor (`Off`/`Light`/`Medium`/`Heavy`), Reverb (`Plate`/`Hall`/`Studio` + intensity + monitor), Headphone Monitor Mix (`Mic`/`Playback`), Neutral/Factory presets, and keyboard shortcuts (`j`/`k`/`h`/`l`/`m`/`r`/`Esc`).

---

## Phase 4 — Third-Party Plugin `.luau` Extensions

### WI-21: OmaRGB Hardware Lighting (`extensions/omargb/*.luau`)
**Why `.luau` shines here:** Because Luau has native **`buffer`** (`buffer.readu32`/`writeu32`/`readu16`/`readu8`), implementing the entire OpenRGB binary TCP SDK v0–v4 directly in `extensions/omargb/protocol.luau` over `shell.socket.tcp` **eliminates the 986-line Python bridge AND requires zero OpenRGB-specific Rust code in `runeshell`!**

- **Rust host capabilities**: Only generic `shell.socket.tcp` (`TCP_NODELAY`, raw `buffer` send/recv), `shell.theme.on_change`, `shell.config.update_self`, `shell.process.spawn_detached`, `shell.ipc.register("omargb")`.
- **`.luau` extension (`init.luau`, `protocol.luau`, `model.luau`, `panel.luau`)**:
  - `protocol.luau`: OpenRGB binary SDK v0–v4 (`ORGB` 16-byte LE header, packets `0`/`1`/`40`/`50`/`100`/`150–152`/`1050`/`1051`/`1101`/`1102`), one-shot detached `openrgb --server --server-port 6742 --noautoconnect` auto-start after 2 `ECONNREFUSED`, unsolicited `DEVICE_LIST_UPDATED` + 2.0s diff-poll with 1.0s write holdoff, 40ms quiet slider coalescing.
  - Live `themeSync` (`true` in your `shell.json`): Subscribes to `shell.theme.on_change` (350ms debounce), applies `ledAccent()` HSV lift (`s >= 5 -> s = max(s, 70), v = max(v, 90)`), skips devices in `off` map. Smart `#000000` blackout preserves `{ mode, color }` in `shell.json`'s `off` map.
  - Bar dot (`iconSlot = 27px`, `78%` circle, `1.5px` border): filled with `summaryColor` when lit, transparent + `0.85` border when off, `0.4` border when disconnected; Left toggles `400px` `KeyboardPanel`, Right applies theme accent, Middle toggles `themeSync`, Tooltip `"OmaRGB · N device(s)"`.
  - Panel: Hero + master stealth switch, disconnected install/start button, 11 circular swatches (Theme Accent + 10 colors + Off), `"Follow the theme accent"` switch, Refresh (`󰑐`), accordion device list (21 device icons, stripped vendor prefix, live dot, per-device Power `󰐥`, Right-click steps mode), Mode dropdown, HSV/Brightness/Speed sliders (normalizing inverted min/max), `"Save to device"` (`󰆓`), vim shortcuts (`j`/`k`/`h`/`l`/`Enter`/`a`/`t`/`o`/`r`/`s`/`Esc`), and all 11 `omargb` IPC commands.

---

### WI-22: Key Visualizer HUD & Controls (`extensions/key-visualizer/*.luau`)
- **Rust host capabilities**: `shell.fs.watch` / `write_atomic`, `shell.ui.set_overlay` (fullscreen click-through HUD + dynamic `OverlayInput::Regions` when `Super` held), `shell.hyprland.eval`, `shell.ipc.register("key-visualizer")`.
- **`.luau` extension (`init.luau`, `hud.luau`, `combo.luau`, `panel.luau`)**:
  - Reuses the existing Hyprland Lua 0.56+ capture hook (`key-visualizer.lua`) with zero root/`evdev` privileges by watching `$XDG_RUNTIME_DIR/omarchy-key-visualizer{,.super}` and `~/.config/omarchy/key-visualizer.{json,paused}`.
  - Bar widget (`󰌌`): Left/Middle toggles `250px` settings `KeyboardPanel` (Show keys switch writing `"0"`/`"1"` to `.paused`, Combo mode switch, `All keys`/`Bindings` segmented filter, 6-preset position dropdown, 4-way hold-repeat D-pad emitting synthetic arrow preview, Linger `0..10s`, History `1..5`).
  - Fullscreen HUD (`hud.luau`): Click-through keycap stack (`1..5` rows, adaptive up/down stacking, `max(0.25, 1 - pos*0.22)` fade, 1500ms stale-chord release), arcade **Combo mode** (`combo.luau`: HIT `+10` / COMBO multiplier `×1..×8`, 2000ms streak window, `+N` pop text, screen shake, 20+ jitter, 10+ HSV hue cycling), and `SUPER+drag` repositioning (`OverlayInput::Regions` on card + `hyprctl eval` unbind/rebind of `SUPER + mouse:272/273` persisting `offsetX`/`offsetY`).

---

## Phase 5 — Cutover & Verification

### WI-23: Production Cutover, Systemd Unit & Parity Verification
**Requirements:**
1. **Single Systemd User Unit (`systemd/runeshell.service`)**: `Type=notify`, `PartOf=graphical-session.target`, `ConditionEnvironment=WAYLAND_DISPLAY`, `Restart=on-failure` — replaces both `quickshell -n -p /usr/share/omarchy/shell` and `omarchy-startmenu.service`.
2. **Static Analysis & Headless Extension Test Suite**:
   - `mise run luau-check` running `luau-analyze --strict` across all `extensions/**/*.luau` against `types/runeshell.d.luau`.
   - Headless Rust test harness exercising every `.luau` extension's lifecycle (`init`, `render_bar`, `render_panel`, `on_action`, hot-reload, error boundary) and schema-driven Settings UI binding with mocked `shell.*` host services.
3. **IPC & Dev Harness Parity**:
   - Update `dev/hyprland/hyprland-dev.conf` and `scripts/hyprland-dev.sh` for single-daemon `runeshell` + bundled `.luau` extensions.
   - Audit all IPC targets (`omarchy.bar`, `omarchy.workspaces`, `omarchy.indicators`, `omarchy.clock`, `omarchy.weather`, `omarchy.elsewhen`, `omarchy.system-update`, `media`, `omarchy.network`, `omarchy.mv7plus`, `omarchy.power`, `omarchy.monitor`, `omargb`, `key-visualizer`, `launcher`, `settings`, `nightlight`, `idle`).
4. **Visual, Latency & Resource Benchmarks**:
   - Side-by-side screenshot diff against your current Omarchy bar (`base-size = 12`, `opaque`, `1px` borders, `0px` rounding) across dark and light themes.
   - Verify RSS footprint reduction vs `quickshell` (~600 MB) + separate `omarchy-startmenu`, <5ms warm launcher summon, <5ms `.luau` hot-reload, ~0% idle CPU, and `cargo test --workspace` + `clippy` + `typos` + `luau-check` green.
