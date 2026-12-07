//! Declarative shell surface specs, reactive view context, and the [`ShellComponent`] trait.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use rune::{
    Align, Cx, El, KeyEvent, KeyPolicy, OverlayInput, OverlayLevel, OverlayOptions,
    OverlayPlacement, ScreenEdge, Tx,
};
use runeshell_luau::ModalSpec;
use runeshell_services::{HyprlandSnapshot, ShellSnapshot, ThemeSource};
use serde::{Deserialize, Serialize};

const DEFAULT_MONITOR_WIDTH: f32 = 1440.0;
const DEFAULT_MONITOR_HEIGHT: f32 = 900.0;

/// Four-edge screen attachment for docked or floating shell bars and struts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BarEdge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl BarEdge {
    /// Returns `true` for horizontal (`Top` / `Bottom`) bars.
    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }

    /// Returns `true` for vertical (`Left` / `Right`) bars.
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Maps horizontal edges to Rune's [`ScreenEdge`]; returns `None` for vertical edges.
    #[must_use]
    pub const fn screen_edge(self) -> Option<ScreenEdge> {
        match self {
            Self::Top => Some(ScreenEdge::Top),
            Self::Bottom => Some(ScreenEdge::Bottom),
            Self::Left | Self::Right => None,
        }
    }

    /// Converts a Rune [`ScreenEdge`] into a [`BarEdge`].
    #[must_use]
    pub const fn from_screen_edge(edge: ScreenEdge) -> Self {
        match edge {
            ScreenEdge::Top => Self::Top,
            ScreenEdge::Bottom => Self::Bottom,
        }
    }

    /// Parses a case-insensitive edge name (`"top"`, `"bottom"`, `"left"`, `"right"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "top" => Some(Self::Top),
            "bottom" => Some(Self::Bottom),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

impl From<ScreenEdge> for BarEdge {
    fn from(edge: ScreenEdge) -> Self {
        Self::from_screen_edge(edge)
    }
}

/// Declarative screen placement for a shell surface (bar, floating panel, OSD, or full-screen
/// overlay).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SurfacePlacement {
    /// Edge-anchored horizontal bar whose width dynamically tracks the target monitor.
    Bar {
        edge: ScreenEdge,
        height: f32,
        /// Horizontal inset applied on both sides when `ShellPrefs::floating_bar` is enabled.
        floating_margin_x: f32,
        /// Edge margin applied when `ShellPrefs::floating_bar` is enabled.
        floating_margin_y: f32,
    },
    /// Four-edge bar supporting `Top`, `Bottom`, `Left`, and `Right` docking or floating modes.
    BarEdge {
        edge: BarEdge,
        thickness: f32,
        /// Horizontal inset applied when `ShellPrefs::floating_bar` is enabled.
        floating_margin_x: f32,
        /// Vertical inset applied when `ShellPrefs::floating_bar` is enabled.
        floating_margin_y: f32,
    },
    /// Fixed-size panel anchored to a screen edge and aligned along it.
    Edge {
        edge: ScreenEdge,
        margin: f32,
        align: Align,
        inset: f32,
        size: (f32, f32),
    },
    /// Explicitly positioned rectangle in output-local logical coordinates.
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    },
    /// Full-display overlay covering the entire monitor.
    FullScreen,
}

impl SurfacePlacement {
    /// Computes the `(size, OverlayPlacement)` pair to pass to Rune's layer-shell overlay for the
    /// given monitor logical width, shell preferences, and whether an active exclusive-zone strut
    /// is reserving this bar's edge space.
    #[must_use]
    pub fn resolve(
        &self,
        monitor_width: f32,
        prefs: &ShellPrefs,
        exclusive_zone_active: bool,
    ) -> ((f32, f32), OverlayPlacement) {
        self.resolve_with_size(
            (monitor_width, DEFAULT_MONITOR_HEIGHT),
            prefs,
            exclusive_zone_active,
        )
    }

    /// Computes `(size, OverlayPlacement)` using both logical width and height of the target
    /// monitor (required for vertical `Left`/`Right` bars and full-screen overlays).
    #[must_use]
    pub fn resolve_with_size(
        &self,
        monitor_size: (f32, f32),
        prefs: &ShellPrefs,
        exclusive_zone_active: bool,
    ) -> ((f32, f32), OverlayPlacement) {
        self.resolve_with_bleed(monitor_size, prefs, exclusive_zone_active, 0.0)
    }

    /// Computes `(size, OverlayPlacement)` with an additional transparent `shadow_bleed` expansion
    /// (in logical pixels) along the bar's inward thickness axis so drop shadows and accent glow
    /// render unclipped without expanding the Wayland exclusive zone.
    #[must_use]
    pub fn resolve_with_bleed(
        &self,
        monitor_size: (f32, f32),
        prefs: &ShellPrefs,
        exclusive_zone_active: bool,
        shadow_bleed: f32,
    ) -> ((f32, f32), OverlayPlacement) {
        let width = if monitor_size.0.is_finite() && monitor_size.0 >= 320.0 {
            monitor_size.0
        } else {
            DEFAULT_MONITOR_WIDTH
        };
        let height_mon = if monitor_size.1.is_finite() && monitor_size.1 >= 240.0 {
            monitor_size.1
        } else {
            DEFAULT_MONITOR_HEIGHT
        };

        match *self {
            Self::Bar {
                edge,
                height,
                floating_margin_x,
                floating_margin_y,
            } => resolve_bar_geometry_with_bleed(
                BarEdge::from_screen_edge(edge),
                height,
                floating_margin_x,
                floating_margin_y,
                (width, height_mon),
                prefs,
                exclusive_zone_active,
                shadow_bleed,
            ),
            Self::BarEdge {
                edge,
                thickness,
                floating_margin_x,
                floating_margin_y,
            } => resolve_bar_geometry_with_bleed(
                edge,
                thickness,
                floating_margin_x,
                floating_margin_y,
                (width, height_mon),
                prefs,
                exclusive_zone_active,
                shadow_bleed,
            ),
            Self::Edge {
                edge,
                margin,
                align,
                inset,
                size,
            } => (
                size,
                OverlayPlacement::Edge {
                    edge,
                    margin,
                    align,
                    inset,
                },
            ),
            Self::Rect {
                x,
                y,
                width: w,
                height: h,
            } => (
                (w, h),
                OverlayPlacement::Rect {
                    x,
                    y,
                    width: w,
                    height: h,
                },
            ),
            Self::FullScreen => ((width, height_mon), OverlayPlacement::FullScreen),
        }
    }

    /// Returns `true` if this placement represents a screen-edge bar (`Bar` or `BarEdge`).
    #[must_use]
    pub const fn is_bar(&self) -> bool {
        matches!(self, Self::Bar { .. } | Self::BarEdge { .. })
    }

    /// Returns a copy of this placement with an overridden bar thickness (e.g. raised for a
    /// hardware display notch). Non-bar placements are returned unchanged.
    #[must_use]
    pub const fn with_bar_thickness(self, thickness: f32) -> Self {
        match self {
            Self::Bar {
                edge,
                floating_margin_x,
                floating_margin_y,
                ..
            } => Self::Bar {
                edge,
                height: thickness,
                floating_margin_x,
                floating_margin_y,
            },
            Self::BarEdge {
                edge,
                floating_margin_x,
                floating_margin_y,
                ..
            } => Self::BarEdge {
                edge,
                thickness,
                floating_margin_x,
                floating_margin_y,
            },
            other => other,
        }
    }

    /// Returns a copy of this placement with overridden floating island margins (`x`, `y`).
    /// Non-bar placements are returned unchanged.
    #[must_use]
    pub const fn with_floating_margins(self, margin_x: f32, margin_y: f32) -> Self {
        match self {
            Self::Bar { edge, height, .. } => Self::Bar {
                edge,
                height,
                floating_margin_x: margin_x,
                floating_margin_y: margin_y,
            },
            Self::BarEdge {
                edge, thickness, ..
            } => Self::BarEdge {
                edge,
                thickness,
                floating_margin_x: margin_x,
                floating_margin_y: margin_y,
            },
            other => other,
        }
    }

    /// Returns the Wayland `zwlr_layer_shell_v1` `(ScreenEdge, exclusive_zone_px)` for horizontal
    /// bars. Prefer [`Self::exclusive_zone_edge`] for four-edge (`Top`/`Bottom`/`Left`/`Right`)
    /// strut reservation.
    #[must_use]
    pub fn exclusive_zone(&self, prefs: &ShellPrefs) -> Option<(ScreenEdge, u32)> {
        let (edge, px) = self.exclusive_zone_edge(prefs)?;
        edge.screen_edge().map(|screen_edge| (screen_edge, px))
    }

    /// Returns the Wayland `zwlr_layer_shell_v1` `(BarEdge, exclusive_zone_px)` this placement
    /// should reserve so tiled windows stay clear of docked or floating bars on any edge.
    #[must_use]
    pub fn exclusive_zone_edge(&self, prefs: &ShellPrefs) -> Option<(BarEdge, u32)> {
        match *self {
            Self::Bar {
                edge,
                height,
                floating_margin_y,
                ..
            } => compute_zone_px(
                BarEdge::from_screen_edge(edge),
                height,
                floating_margin_y,
                prefs,
            ),
            Self::BarEdge {
                edge,
                thickness,
                floating_margin_x,
                floating_margin_y,
            } => {
                let outer_margin = if edge.is_horizontal() {
                    floating_margin_y
                } else {
                    floating_margin_x
                };
                compute_zone_px(edge, thickness, outer_margin, prefs)
            }
            Self::Edge { .. } | Self::Rect { .. } | Self::FullScreen => None,
        }
    }
}

fn compute_zone_px(
    edge: BarEdge,
    thickness: f32,
    outer_margin: f32,
    prefs: &ShellPrefs,
) -> Option<(BarEdge, u32)> {
    let total = if prefs.floating_bar {
        thickness + outer_margin
    } else {
        thickness
    };
    let px = if total.is_finite() && total > 0.0 {
        total.ceil() as u32
    } else {
        0
    };
    (px > 0).then_some((edge, px))
}

/// Resolved outward bleed padding (in logical pixels) around the visible bar strip inside its
/// Wayland layer-shell surface buffer.
///
/// - `inward`: bleed toward the desktop workspace (`shadow_bleed` when active).
/// - `outer`: bleed toward the screen edge (`0.0` when docked; `shadow_bleed.min(outer_margin)`
///   when floating).
/// - `side`: symmetric bleed along both ends of the bar's main axis (`0.0` when docked;
///   `shadow_bleed.min(side_margin)` when floating).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BarBleedInsets {
    pub inward: f32,
    pub outer: f32,
    pub side: f32,
}

/// Computes the exact `(inward, outer, side)` shadow/glow bleed padding for a bar on `edge`.
///
/// Docked bars expand only along the `inward` axis facing the desktop workspace. Floating bars
/// expand inward by `shadow_bleed`, outward toward the screen edge by up to the outer floating
/// margin, and symmetrically on both ends by up to the available horizontal/vertical floating
/// margin so drop shadows and accent glow render unclipped on all four sides.
#[must_use]
pub fn compute_bar_bleed_insets(
    edge: BarEdge,
    monitor_size: (f32, f32),
    floating_margins: Option<(f32, f32)>,
    shadow_bleed: f32,
) -> BarBleedInsets {
    let bleed = if shadow_bleed.is_finite() {
        shadow_bleed.max(0.0)
    } else {
        0.0
    };
    if bleed <= 0.0 {
        return BarBleedInsets::default();
    }
    let Some((fx_raw, fy_raw)) = floating_margins else {
        return BarBleedInsets {
            inward: bleed,
            outer: 0.0,
            side: 0.0,
        };
    };
    let fx = if fx_raw.is_finite() {
        fx_raw.max(0.0)
    } else {
        0.0
    };
    let fy = if fy_raw.is_finite() {
        fy_raw.max(0.0)
    } else {
        0.0
    };
    let mon_w = if monitor_size.0.is_finite() && monitor_size.0 >= 320.0 {
        monitor_size.0
    } else {
        DEFAULT_MONITOR_WIDTH
    };
    let mon_h = if monitor_size.1.is_finite() && monitor_size.1 >= 240.0 {
        monitor_size.1
    } else {
        DEFAULT_MONITOR_HEIGHT
    };

    match edge {
        BarEdge::Top | BarEdge::Bottom => {
            let bar_w = (mon_w - 2.0 * fx).max(320.0).min(mon_w);
            let avail_side = ((mon_w - bar_w) * 0.5).max(0.0);
            BarBleedInsets {
                inward: bleed,
                outer: bleed.min(fy),
                side: bleed.min(avail_side),
            }
        }
        BarEdge::Left | BarEdge::Right => {
            let bar_h = (mon_h - 2.0 * fy).max(240.0).min(mon_h);
            let avail_side = ((mon_h - bar_h) * 0.5).max(0.0);
            BarBleedInsets {
                inward: bleed,
                outer: bleed.min(fx),
                side: bleed.min(avail_side),
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal bar geometry helper takes explicit edge, thickness, margins, monitor, prefs, strut flag, and shadow bleed"
)]
fn resolve_bar_geometry_with_bleed(
    edge: BarEdge,
    thickness: f32,
    floating_margin_x: f32,
    floating_margin_y: f32,
    monitor_size: (f32, f32),
    prefs: &ShellPrefs,
    exclusive_zone_active: bool,
    shadow_bleed: f32,
) -> ((f32, f32), OverlayPlacement) {
    let (width, height_mon) = monitor_size;
    let fx = if floating_margin_x.is_finite() {
        floating_margin_x.max(0.0)
    } else {
        0.0
    };
    let fy = if floating_margin_y.is_finite() {
        floating_margin_y.max(0.0)
    } else {
        0.0
    };
    let floating_margins = prefs.floating_bar.then_some((fx, fy));
    let insets =
        compute_bar_bleed_insets(edge, (width, height_mon), floating_margins, shadow_bleed);

    match edge {
        BarEdge::Top | BarEdge::Bottom => {
            let screen_edge = match edge {
                BarEdge::Top => ScreenEdge::Top,
                BarEdge::Bottom => ScreenEdge::Bottom,
                BarEdge::Left | BarEdge::Right => unreachable!(),
            };
            let (bar_w, desired_margin) = if prefs.floating_bar {
                (
                    (width - 2.0 * fx).max(320.0).min(width),
                    (fy - insets.outer).max(0.0),
                )
            } else {
                (width, 0.0)
            };
            let surface_w = bar_w + 2.0 * insets.side;
            let surface_h = thickness + insets.outer + insets.inward;
            // Rune overlays use `exclusive_zone = 0`, so the compositor pushes them inward past
            // our strut's reserved zone. Pulling back by `-zone_px` (strictly based on `thickness`
            // and `fy`, never `shadow_bleed`) lands the bar strip flush inside its own reserved
            // space while tiled windows remain clear of the strut and the transparent bleed
            // overlaps cleanly around the bar.
            let zone_offset = if exclusive_zone_active {
                compute_zone_px(edge, thickness, fy, prefs)
                    .map_or(0.0, |(_, zone_px)| zone_px as f32)
            } else {
                0.0
            };
            (
                (surface_w, surface_h),
                OverlayPlacement::Edge {
                    edge: screen_edge,
                    margin: desired_margin - zone_offset,
                    align: Align::Center,
                    inset: 0.0,
                },
            )
        }
        BarEdge::Left | BarEdge::Right => {
            let (bar_h, margin_x, margin_y) = if prefs.floating_bar {
                let h = (height_mon - 2.0 * fy).max(240.0).min(height_mon);
                let eff_y = ((height_mon - h) * 0.5).max(0.0);
                (h, fx, (eff_y - insets.side).max(0.0))
            } else {
                (height_mon, 0.0, 0.0)
            };
            let surface_w = thickness + insets.outer + insets.inward;
            let surface_h = bar_h + 2.0 * insets.side;
            let x = match edge {
                BarEdge::Left => (margin_x - insets.outer).max(0.0),
                BarEdge::Right => (width - thickness - insets.inward - margin_x).max(0.0),
                BarEdge::Top | BarEdge::Bottom => unreachable!(),
            };
            (
                (surface_w, surface_h),
                OverlayPlacement::Rect {
                    x,
                    y: margin_y,
                    width: surface_w,
                    height: surface_h,
                },
            )
        }
    }
}

/// Declarative metadata describing a shell surface mounted by [`crate::ShellHost`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceSpec {
    /// Stable component & IPC target identifier (e.g. `"status-bar"`, `"quick-panel"`).
    pub id: &'static str,
    /// Wayland `zwlr_layer_shell_v1` namespace (visible in `hyprctl layers`).
    pub namespace: &'static str,
    /// Placement strategy on the active monitor.
    pub placement: SurfacePlacement,
    /// Layer stacking priority.
    pub level: OverlayLevel,
    /// Keyboard focus policy (`None` for bars, `OnDemand` or `Exclusive` for drawers/launchers).
    pub keys: KeyPolicy,
    /// Pointer input policy (`All`, `Regions`, or `None`).
    pub input: OverlayInput,
    /// Whether the surface is shown automatically when the daemon starts.
    pub visible_on_start: bool,
    /// Automatically size surface height to content (`ConfiguredOverlay::fit_height`).
    pub fit_height: bool,
}

impl SurfaceSpec {
    /// Returns whether this surface should allocate an offscreen prewarm buffer before first show.
    ///
    /// Always-visible surfaces (`visible_on_start = true`, e.g. bars and active HUDs) and small
    /// non-fullscreen popups prewarm for instant first-frame presentation, while hidden-on-start
    /// [`SurfacePlacement::FullScreen`] overlays (`luau-modal`, `luau-panel`, hidden `luau-hud`)
    /// stay lazy (`false`) so idle fullscreen buffers are not pinned 24/7.
    #[must_use]
    pub const fn should_prewarm(&self) -> bool {
        self.visible_on_start || !matches!(self.placement, SurfacePlacement::FullScreen)
    }

    /// Builds Rune's [`OverlayOptions`] for the current monitor width and shell preferences.
    #[must_use]
    pub fn overlay_options(
        &self,
        monitor_width: f32,
        prefs: &ShellPrefs,
    ) -> ((f32, f32), OverlayOptions) {
        self.overlay_options_for_size((monitor_width, DEFAULT_MONITOR_HEIGHT), prefs)
    }

    /// Builds Rune's [`OverlayOptions`] for an explicit monitor `(width, height)`.
    #[must_use]
    pub fn overlay_options_for_size(
        &self,
        monitor_size: (f32, f32),
        prefs: &ShellPrefs,
    ) -> ((f32, f32), OverlayOptions) {
        let (size, placement) = self.placement.resolve_with_size(monitor_size, prefs, false);
        let options = OverlayOptions {
            placement: Some(placement),
            level: self.level,
            keys: self.keys,
            input: self.input,
            prewarm: self.should_prewarm(),
            ..OverlayOptions::default()
        };
        (size, options)
    }
}

/// Shared visual & layout preferences synchronized across all shell surfaces.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ShellPrefs {
    /// Renders edge bars as inset floating islands instead of edge-to-edge docks.
    pub floating_bar: bool,
}

/// Serializable summary of a registered surface (returned by IPC `list` and `status`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SurfaceSummary {
    pub id: String,
    pub namespace: String,
    pub visible: bool,
}

/// Shared runtime state of the currently active standalone Luau modal surface.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveModal {
    pub ext_id: String,
    pub spec: ModalSpec,
    pub open_generation: u64,
    pub args: serde_json::Value,
    pub monitor_name: Option<String>,
    pub monitor_global_id: Option<u32>,
}

/// Thread-safe handle coordinating the active standalone Luau modal between
/// [`crate::ShellController`] and `LuauModalSurface`.
pub type ActiveModalState = Arc<Mutex<Option<ActiveModal>>>;

/// Typed actions emitted by shell components to drive compositor or shell-host behavior.
#[derive(Clone, Debug, PartialEq)]
pub enum ShellAction {
    SwitchWorkspace(i32),
    ShowSurface(String),
    HideSurface(String),
    ToggleSurface(String),
    CycleTheme,
    SetThemeSource(ThemeSource),
    ReloadTheme,
    ReloadHyprland,
    ToggleBarFloating,
    ToggleBarHidden,
    SetBarHidden(bool),
    SyncBarHidden,
    ToggleLauncher {
        route: String,
    },
    OpenLauncherSettings,
    OpenSettings {
        page: Option<String>,
    },
    OpenModal {
        modal_id: String,
        args: serde_json::Value,
        monitor: Option<String>,
    },
    ToggleModal {
        modal_id: String,
        args: serde_json::Value,
        monitor: Option<String>,
    },
    CloseModal {
        modal_id: Option<String>,
        reason: Option<String>,
    },
    ToggleDnd,
    DismissNotification {
        all: bool,
    },
    InvokeNotification,
    TogglePanel(String),
    SetNotificationKeyboardMode(bool),
    SetNotificationAppMuted {
        app_name: String,
        muted: bool,
    },
    FocusNotificationWindow {
        sender_pid: Option<u32>,
        desktop_entry: Option<String>,
        app_name: String,
    },
    SendTestNotification,
    SpawnCommand(String),
    RequestPopout {
        owner_id: String,
        anchor_rect: [f32; 4],
        monitor_global_id: Option<u32>,
    },
    DismissPopout,
    ShowTooltip {
        owner_id: String,
        text: String,
        anchor_rect: [f32; 4],
        monitor_global_id: Option<u32>,
    },
    ShowPanelTooltip {
        owner_id: String,
        text: String,
        anchor_rect: [f32; 4],
        monitor_global_id: Option<u32>,
    },
    HideTooltip {
        owner_id: Option<String>,
    },
    Quit,
}

/// Thread-safe handle allowing any component event handler to trigger [`ShellAction`]s.
#[derive(Clone)]
pub struct ShellDispatcher {
    handler: Arc<dyn Fn(ShellAction) + Send + Sync>,
}

impl ShellDispatcher {
    /// Creates a new dispatcher backed by `handler`.
    #[must_use]
    pub fn new(handler: impl Fn(ShellAction) + Send + Sync + 'static) -> Self {
        Self {
            handler: Arc::new(handler),
        }
    }

    /// Creates a no-op dispatcher (useful for headless tests and static previews).
    #[must_use]
    pub fn noop() -> Self {
        Self::new(|_| {})
    }

    /// Dispatches a [`ShellAction`] to the shell runtime.
    pub fn dispatch(&self, action: ShellAction) {
        (self.handler)(action);
    }
}

/// Read-only reactive state passed to a [`ShellComponent`] on every view render.
#[derive(Clone)]
pub struct SurfaceContext {
    pub surface_id: &'static str,
    pub snapshot: ShellSnapshot,
    pub prefs: ShellPrefs,
    pub visible_surfaces: BTreeSet<String>,
    pub preview_mode: bool,
    pub socket_label: String,
    /// Wayland connector name of the monitor hosting this surface (e.g. `"DP-1"`, `"eDP-1"`).
    pub monitor_name: Option<String>,
    /// Wayland `wl_output` registry global ID for this surface's monitor.
    pub monitor_global_id: Option<u32>,
    /// Logical `(width, height)` in Wayland points of this surface's monitor.
    pub monitor_size: (f32, f32),
    /// Live floating bar `(margin_x, margin_y)` insets from runtime settings (used when
    /// `prefs.floating_bar` is enabled for 4-sided shadow bleed and coordinate translation).
    pub floating_margins: (f32, f32),
    /// Whether the shell bar is globally hidden via `bar-off`.
    pub bar_hidden: bool,
    /// Whether a fullscreen window currently covers this surface's monitor.
    pub under_fullscreen: bool,
    /// ID of the bar widget currently owning an open popup or panel (renders 2px accent indicator).
    pub active_popout_owner: Option<String>,
    /// Monotonic animation phase clock in seconds (updated only while `needs_animation` is `true`).
    pub elapsed_secs: f32,
}

impl SurfaceContext {
    /// Returns `true` if the named surface is currently visible.
    #[must_use]
    pub fn is_surface_visible(&self, id: &str) -> bool {
        self.visible_surfaces.contains(id)
    }

    /// Returns `true` if `owner_id` currently owns an open popup or keyboard panel.
    #[must_use]
    pub fn is_popout_owner(&self, owner_id: &str) -> bool {
        self.active_popout_owner.as_deref() == Some(owner_id)
    }

    /// Resolves the logical width of this surface's monitor, falling back to the focused Hyprland
    /// monitor or `1440.0`.
    #[must_use]
    pub fn monitor_width(&self) -> f32 {
        if self.monitor_size.0.is_finite() && self.monitor_size.0 >= 320.0 {
            self.monitor_size.0
        } else {
            monitor_logical_width(&self.snapshot.hyprland)
        }
    }

    /// Resolves the logical height of this surface's monitor, falling back to the focused Hyprland
    /// monitor or `900.0`.
    #[must_use]
    pub fn monitor_height(&self) -> f32 {
        if self.monitor_size.1.is_finite() && self.monitor_size.1 >= 240.0 {
            self.monitor_size.1
        } else {
            monitor_logical_size(&self.snapshot.hyprland).1
        }
    }
}

/// Extracts the focused monitor's logical `(width, height)` from a [`HyprlandSnapshot`], falling
/// back to `(1440.0, 900.0)` when disconnected.
#[must_use]
pub fn monitor_logical_size(hypr: &HyprlandSnapshot) -> (f32, f32) {
    hypr.focused_monitor()
        .map_or((DEFAULT_MONITOR_WIDTH, DEFAULT_MONITOR_HEIGHT), |m| {
            m.logical_size()
        })
}

/// Extracts the focused monitor's logical width from a [`HyprlandSnapshot`], falling back to
/// `1440.0` when disconnected.
#[must_use]
pub fn monitor_logical_width(hypr: &HyprlandSnapshot) -> f32 {
    monitor_logical_size(hypr).0
}

/// Rune state container hosted inside each overlay surface.
///
/// Separating the boxed [`ShellComponent`] from [`SurfaceContext`] and [`ShellDispatcher`] lets
/// every component render and emit actions cleanly on one concrete Rune state type.
pub struct SurfaceHost {
    pub component: Box<dyn ShellComponent>,
    pub ctx: SurfaceContext,
    pub dispatcher: ShellDispatcher,
    pub(crate) animation_waker: Option<rune::Waker>,
    pub(crate) animation_armed: AtomicBool,
}

impl SurfaceHost {
    /// Creates a new [`SurfaceHost`] wrapping `component`, `ctx`, and `dispatcher` (without an
    /// active layer-shell animation waker, suitable for headless tests).
    #[must_use]
    pub fn new(
        component: Box<dyn ShellComponent>,
        ctx: SurfaceContext,
        dispatcher: ShellDispatcher,
    ) -> Self {
        Self {
            component,
            ctx,
            dispatcher,
            animation_waker: None,
            animation_armed: AtomicBool::new(false),
        }
    }

    /// Emits a [`ShellAction`] through the host runtime dispatcher.
    ///
    /// Tooltips emitted from non-bar overlays (such as fullscreen `luau-panel` surfaces) already
    /// carry monitor-local layout coordinates and are rewritten to
    /// [`ShellAction::ShowPanelTooltip`] so they stay anchored to their panel control rather than
    /// snapping onto the bar strip.
    pub fn dispatch(&self, action: ShellAction) {
        let action = match action {
            ShellAction::ShowTooltip {
                owner_id,
                text,
                anchor_rect,
                monitor_global_id,
            } if !self.component.spec().placement.is_bar() => ShellAction::ShowPanelTooltip {
                owner_id,
                text,
                anchor_rect,
                monitor_global_id,
            },
            other => other,
        };
        self.dispatcher.dispatch(action);
    }
}

/// Modular desktop shell component (Quickshell `PanelWindow` / module equivalent).
pub trait ShellComponent: Send + 'static {
    /// Declares this component's layer-shell surface placement, sizing, and input policies.
    fn spec(&self) -> SurfaceSpec;

    /// Renders this component's Rune element tree from the latest reactive [`SurfaceContext`].
    fn view(&self, ctx: &SurfaceContext, cx: &mut Cx<SurfaceHost>) -> El;

    /// Returns `true` when this component currently has an active frame-paced animation (such as a
    /// scrolling marquee or pulsing progress indicator) requiring smooth ~60fps polling ticks.
    fn needs_animation(&self, _ctx: &SurfaceContext) -> bool {
        false
    }

    /// Returns `true` if this component consumes 1-second [`runeshell_services::ServiceSlice::Clock`]
    /// ticks directly (legacy Rust [`StatusBar`]). Luau bar extensions schedule their own wall-clock
    /// timers, so `LuauStatusBar` and panels default to `false` to avoid waking every second at idle.
    fn wants_clock_ticks(&self) -> bool {
        false
    }

    /// Optional lifecycle hook invoked when the host hides this surface so components can release
    /// transient resources (such as modal wallpaper decode pools) immediately even if Rune skips
    /// `view()` while hidden.
    fn on_hide(&mut self) {}

    /// Optional keyboard handler for focusable overlays (`KeyPolicy::OnDemand` / `Exclusive`).
    fn on_key(
        &mut self,
        _ctx: &SurfaceContext,
        _key: &KeyEvent,
        _tx: &mut Tx,
        _dispatcher: &ShellDispatcher,
    ) -> bool {
        false
    }

    /// Optional Quickshell-style IPC handler (`runeshell ipc call <id> <action> [args...]`).
    fn on_ipc(
        &self,
        action: &str,
        _args: &[String],
        _dispatcher: &ShellDispatcher,
    ) -> Result<String, String> {
        Err(format!(
            "component `{}` does not handle IPC action `{action}`",
            self.spec().id
        ))
    }
}
