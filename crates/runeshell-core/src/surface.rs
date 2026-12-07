//! Declarative shell surface specs, reactive view context, and the [`ShellComponent`] trait.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use rune::{
    Align, Cx, Display, DisplayEvent, El, ExclusiveZone, KeyEvent, KeyPolicy, NativeDisplayId,
    OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement, ScreenEdge, Tx, WaylandLayer,
};
use runeshell_luau::ModalSpec;
use runeshell_services::{HyprlandSnapshot, ShellSnapshot, ThemeSource};
use serde::{Deserialize, Serialize};

const DEFAULT_MONITOR_WIDTH: f32 = 1440.0;
const DEFAULT_MONITOR_HEIGHT: f32 = 900.0;

/// Live Wayland output descriptor tracked from Rune's native display events (`App::on_displays`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OutputInfo {
    /// Wayland registry global name (passed to `NativeDisplayId::Wayland(global_name)`).
    pub global_name: u32,
    /// Connector name reported by the compositor (e.g. `"DP-1"`, `"eDP-1"`).
    pub connector_name: String,
    /// Logical output width in Wayland points (accounting for scale and 90°/270° rotation).
    pub logical_width: f32,
    /// Logical output height in Wayland points (accounting for scale and 90°/270° rotation).
    pub logical_height: f32,
    /// Effective output scale factor (integer or fractional).
    pub scale: f32,
}

impl OutputInfo {
    /// Returns the output's logical `(width, height)`.
    #[must_use]
    pub const fn logical_size(&self) -> (f32, f32) {
        (self.logical_width, self.logical_height)
    }
}

/// Lifecycle notification emitted whenever the Wayland output topology changes.
#[derive(Clone, Debug, PartialEq)]
pub enum OutputChangeEvent {
    /// A new Wayland output became available.
    Added(OutputInfo),
    /// An existing Wayland output changed mode, scale, rotation, or connector name.
    Updated(OutputInfo),
    /// A Wayland output was disconnected.
    Removed {
        global_name: u32,
        connector_name: String,
    },
}

/// Builds an [`OutputInfo`] from resolved Wayland display metadata (`global_name`, optional
/// connector name, physical `(width, height)`, effective `scale`, and `native_bounds`).
#[must_use]
pub fn output_info_from_wayland_parts(
    global_name: u32,
    name: Option<&str>,
    physical_size: (u32, u32),
    scale: f64,
    native_bounds: [f64; 4],
) -> OutputInfo {
    let eff_scale = if scale.is_finite() && scale > 0.0 {
        scale as f32
    } else {
        1.0
    };
    let logical_width = if native_bounds[2].is_finite() && native_bounds[2] > 0.0 {
        native_bounds[2] as f32
    } else {
        (physical_size.0 as f32) / eff_scale
    };
    let logical_height = if native_bounds[3].is_finite() && native_bounds[3] > 0.0 {
        native_bounds[3] as f32
    } else {
        (physical_size.1 as f32) / eff_scale
    };
    let connector_name = name
        .filter(|n| !n.is_empty())
        .map_or_else(|| format!("wl-output-{global_name}"), str::to_owned);
    OutputInfo {
        global_name,
        connector_name,
        logical_width,
        logical_height,
        scale: eff_scale,
    }
}

/// Converts a Rune [`Display`] into a Wayland [`OutputInfo`], returning `None` for non-Wayland
/// displays (or headless virtual displays without a Wayland global ID).
#[must_use]
pub fn output_info_from_rune_display(display: &Display) -> Option<OutputInfo> {
    let global_name = match display.native_id()? {
        NativeDisplayId::Wayland(id) => id,
        _ => return None,
    };
    Some(output_info_from_wayland_parts(
        global_name,
        display.name.as_deref(),
        display.size,
        display.scale,
        display.native_bounds(),
    ))
}

/// Converts a Rune [`DisplayEvent`] (from `App::on_displays`) into an [`OutputChangeEvent`].
#[must_use]
pub fn output_event_from_rune_display_event(event: &DisplayEvent) -> Option<OutputChangeEvent> {
    match event {
        DisplayEvent::Added(display) => {
            output_info_from_rune_display(display).map(OutputChangeEvent::Added)
        }
        DisplayEvent::Changed(display) => {
            output_info_from_rune_display(display).map(OutputChangeEvent::Updated)
        }
        DisplayEvent::Removed(display) => {
            let info = output_info_from_rune_display(display)?;
            Some(OutputChangeEvent::Removed {
                global_name: info.global_name,
                connector_name: info.connector_name,
            })
        }
    }
}

/// Maps a Rune [`OverlayLevel`] onto its native Wayland `zwlr_layer_shell_v1` [`WaylandLayer`].
///
/// - [`OverlayLevel::Status`] maps to [`WaylandLayer::Top`] (Layer 2) so fullscreen games and
///   windows cleanly cover the status bar.
/// - [`OverlayLevel::AboveStatus`] and [`OverlayLevel::AboveOverlays`] map to
///   [`WaylandLayer::Overlay`] (Layer 3) so modals, panels, popouts, toasts, and HUDs sit above
///   fullscreen windows.
#[must_use]
pub const fn wayland_layer_for_level(level: OverlayLevel) -> WaylandLayer {
    match level {
        OverlayLevel::Status => WaylandLayer::Top,
        OverlayLevel::AboveStatus | OverlayLevel::AboveOverlays => WaylandLayer::Overlay,
    }
}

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

    /// Maps all four bar edges directly onto Rune's [`ScreenEdge`].
    #[must_use]
    pub const fn to_screen_edge(self) -> ScreenEdge {
        match self {
            Self::Top => ScreenEdge::Top,
            Self::Bottom => ScreenEdge::Bottom,
            Self::Left => ScreenEdge::Left,
            Self::Right => ScreenEdge::Right,
        }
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
            ScreenEdge::Left => Self::Left,
            ScreenEdge::Right => Self::Right,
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
    /// given monitor logical width and shell preferences.
    #[must_use]
    pub fn resolve(
        &self,
        monitor_width: f32,
        prefs: &ShellPrefs,
    ) -> ((f32, f32), OverlayPlacement) {
        self.resolve_with_size((monitor_width, DEFAULT_MONITOR_HEIGHT), prefs)
    }

    /// Computes `(size, OverlayPlacement)` using both logical width and height of the target
    /// monitor (required for vertical `Left`/`Right` bars and full-screen overlays).
    #[must_use]
    pub fn resolve_with_size(
        &self,
        monitor_size: (f32, f32),
        prefs: &ShellPrefs,
    ) -> ((f32, f32), OverlayPlacement) {
        self.resolve_with_bleed(monitor_size, prefs, 0.0)
    }

    /// Computes `(size, OverlayPlacement)` with an additional transparent `shadow_bleed` expansion
    /// (in logical pixels) along the bar's inward thickness axis so drop shadows and accent glow
    /// render unclipped without expanding the Wayland exclusive zone.
    #[must_use]
    pub fn resolve_with_bleed(
        &self,
        monitor_size: (f32, f32),
        prefs: &ShellPrefs,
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

    /// Returns `true` when this placement should stretch across its anchored edge via Rune's
    /// native `ConfiguredOverlay::span_edge(true)`.
    #[must_use]
    pub const fn span_edge(&self) -> bool {
        self.is_bar()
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

    /// Returns the Wayland `zwlr_layer_shell_v1` `(ScreenEdge, exclusive_zone_px)` reserved by
    /// docked bars on any edge, or `None` for floating bars and non-bar placements.
    #[must_use]
    pub fn exclusive_zone(&self, prefs: &ShellPrefs) -> Option<(ScreenEdge, u32)> {
        let (edge, px) = self.exclusive_zone_edge(prefs)?;
        Some((edge.to_screen_edge(), px))
    }

    /// Returns the Wayland `zwlr_layer_shell_v1` `(BarEdge, exclusive_zone_px)` this placement
    /// reserves when docked (`!prefs.floating_bar`), or `None` when floating or non-bar.
    #[must_use]
    pub fn exclusive_zone_edge(&self, prefs: &ShellPrefs) -> Option<(BarEdge, u32)> {
        if prefs.floating_bar {
            return None;
        }
        match *self {
            Self::Bar { edge, height, .. } => {
                compute_zone_px(BarEdge::from_screen_edge(edge), height)
            }
            Self::BarEdge {
                edge, thickness, ..
            } => compute_zone_px(edge, thickness),
            Self::Edge { .. } | Self::Rect { .. } | Self::FullScreen => None,
        }
    }

    /// Resolves this placement's native Rune [`ExclusiveZone`] policy.
    ///
    /// - Docked, visible bars (`!prefs.floating_bar && !bar_hidden`) reserve their exact logical
    ///   thickness (`ExclusiveZone::Reserve(px)`).
    /// - Floating or hidden bars reserve no space (`ExclusiveZone::None`).
    /// - Fullscreen overlays (modals, HUDs, toasts, fullscreen scrims) ignore bar exclusive zones
    ///   (`ExclusiveZone::Ignore`) so they cover the full output cleanly.
    /// - Edge drawers, popout cards, and rect tooltips use `ExclusiveZone::None`.
    #[must_use]
    pub fn wayland_exclusive_zone(&self, prefs: &ShellPrefs, bar_hidden: bool) -> ExclusiveZone {
        match *self {
            Self::Bar { .. } | Self::BarEdge { .. } => {
                if bar_hidden || prefs.floating_bar {
                    ExclusiveZone::None
                } else {
                    self.exclusive_zone_edge(prefs)
                        .map_or(ExclusiveZone::None, |(_, px)| ExclusiveZone::Reserve(px))
                }
            }
            Self::FullScreen => ExclusiveZone::Ignore,
            Self::Edge { .. } | Self::Rect { .. } => ExclusiveZone::None,
        }
    }
}

fn compute_zone_px(edge: BarEdge, thickness: f32) -> Option<(BarEdge, u32)> {
    let px = if thickness.is_finite() && thickness > 0.0 {
        thickness.ceil() as u32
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

fn resolve_bar_geometry_with_bleed(
    edge: BarEdge,
    thickness: f32,
    floating_margin_x: f32,
    floating_margin_y: f32,
    monitor_size: (f32, f32),
    prefs: &ShellPrefs,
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
            let (bar_w, desired_margin, desired_inset) = if prefs.floating_bar {
                let w = (width - 2.0 * fx).max(320.0).min(width);
                let side_margin = ((width - w) * 0.5).max(0.0);
                (
                    w,
                    (fy - insets.outer).max(0.0),
                    (side_margin - insets.side).max(0.0),
                )
            } else {
                (width, 0.0, 0.0)
            };
            let surface_w = bar_w + 2.0 * insets.side;
            let surface_h = thickness + insets.outer + insets.inward;
            (
                (surface_w, surface_h),
                OverlayPlacement::Edge {
                    edge: edge.to_screen_edge(),
                    margin: desired_margin,
                    align: Align::Center,
                    inset: desired_inset,
                },
            )
        }
        BarEdge::Left | BarEdge::Right => {
            let (bar_h, desired_margin, desired_inset) = if prefs.floating_bar {
                let h = (height_mon - 2.0 * fy).max(240.0).min(height_mon);
                let side_margin = ((height_mon - h) * 0.5).max(0.0);
                (
                    h,
                    (fx - insets.outer).max(0.0),
                    (side_margin - insets.side).max(0.0),
                )
            } else {
                (height_mon, 0.0, 0.0)
            };
            let surface_w = thickness + insets.outer + insets.inward;
            let surface_h = bar_h + 2.0 * insets.side;
            (
                (surface_w, surface_h),
                OverlayPlacement::Edge {
                    edge: edge.to_screen_edge(),
                    margin: desired_margin,
                    align: Align::Center,
                    inset: desired_inset,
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

    /// Resolves the native Wayland `zwlr_layer_shell_v1` [`WaylandLayer`] for this surface.
    #[must_use]
    pub const fn wayland_layer(&self) -> WaylandLayer {
        if self.placement.is_bar() {
            WaylandLayer::Top
        } else {
            wayland_layer_for_level(self.level)
        }
    }

    /// Resolves the native Wayland `zwlr_layer_surface_v1` [`ExclusiveZone`] policy for this
    /// surface using its declared placement.
    #[must_use]
    pub fn wayland_exclusive_zone(&self, prefs: &ShellPrefs, bar_hidden: bool) -> ExclusiveZone {
        self.wayland_exclusive_zone_for(&self.placement, prefs, true, bar_hidden)
    }

    /// Resolves the native Wayland `zwlr_layer_surface_v1` [`ExclusiveZone`] policy for a runtime-
    /// adjusted `placement` (e.g. notch-adapted bar thickness) and current visibility state.
    #[must_use]
    pub fn wayland_exclusive_zone_for(
        &self,
        placement: &SurfacePlacement,
        prefs: &ShellPrefs,
        visible: bool,
        bar_hidden: bool,
    ) -> ExclusiveZone {
        if placement.is_bar() {
            placement.wayland_exclusive_zone(prefs, bar_hidden || !visible)
        } else {
            placement.wayland_exclusive_zone(prefs, bar_hidden)
        }
    }

    /// Returns `true` when this surface should stretch along its anchored screen edge via
    /// `ConfiguredOverlay::span_edge(true)`.
    #[must_use]
    pub const fn span_edge(&self) -> bool {
        self.placement.span_edge()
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
        let (size, placement) = self.placement.resolve_with_size(monitor_size, prefs);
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
