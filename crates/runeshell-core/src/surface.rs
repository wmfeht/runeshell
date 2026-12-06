//! Declarative shell surface specs, reactive view context, and the [`ShellComponent`] trait.

use std::collections::BTreeSet;
use std::sync::Arc;

use rune::{
    Align, Cx, El, KeyEvent, KeyPolicy, OverlayInput, OverlayLevel, OverlayOptions,
    OverlayPlacement, ScreenEdge, Tx,
};
use runeshell_services::{HokumSection, HyprlandSnapshot, ShellSnapshot, ThemeSource};
use serde::Serialize;

const DEFAULT_MONITOR_WIDTH: f32 = 1440.0;

/// Declarative screen placement for a shell surface (bar, floating panel, OSD, or full-screen
/// overlay).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SurfacePlacement {
    /// Edge-anchored horizontal bar whose width dynamically tracks the focused monitor.
    Bar {
        edge: ScreenEdge,
        height: f32,
        /// Horizontal inset applied on both sides when `ShellPrefs::floating_bar` is enabled.
        floating_margin_x: f32,
        /// Edge margin applied when `ShellPrefs::floating_bar` is enabled.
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
        let width = if monitor_width.is_finite() && monitor_width >= 320.0 {
            monitor_width
        } else {
            DEFAULT_MONITOR_WIDTH
        };
        match *self {
            Self::Bar {
                edge,
                height,
                floating_margin_x,
                floating_margin_y,
            } => {
                let (bar_w, desired_margin) = if prefs.floating_bar {
                    (
                        (width - 2.0 * floating_margin_x).max(320.0),
                        floating_margin_y,
                    )
                } else {
                    (width, 0.0)
                };
                // Rune overlays use `exclusive_zone = 0`, so the compositor pushes them inward
                // past our strut's reserved zone. Pulling back by `-zone_px` lands the bar flush
                // inside its own reserved space while tiled windows remain below the strut.
                let zone_offset = if exclusive_zone_active {
                    self.exclusive_zone(prefs)
                        .map_or(0.0, |(_, zone_px)| zone_px as f32)
                } else {
                    0.0
                };
                (
                    (bar_w, height),
                    OverlayPlacement::Edge {
                        edge,
                        margin: desired_margin - zone_offset,
                        align: Align::Center,
                        inset: 0.0,
                    },
                )
            }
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
            Self::FullScreen => ((width, 900.0), OverlayPlacement::FullScreen),
        }
    }

    /// Returns the Wayland `zwlr_layer_shell_v1` `(edge, exclusive_zone_px)` this placement should
    /// reserve so tiled windows stay clear of docked or floating edge bars.
    #[must_use]
    pub fn exclusive_zone(&self, prefs: &ShellPrefs) -> Option<(ScreenEdge, u32)> {
        match *self {
            Self::Bar {
                edge,
                height,
                floating_margin_y,
                ..
            } => {
                let total = if prefs.floating_bar {
                    height + floating_margin_y
                } else {
                    height
                };
                let px = if total.is_finite() && total > 0.0 {
                    total.ceil() as u32
                } else {
                    0
                };
                (px > 0).then_some((edge, px))
            }
            Self::Edge { .. } | Self::FullScreen => None,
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
    /// Builds Rune's [`OverlayOptions`] for the current monitor width and shell preferences.
    #[must_use]
    pub fn overlay_options(
        &self,
        monitor_width: f32,
        prefs: &ShellPrefs,
    ) -> ((f32, f32), OverlayOptions) {
        let (size, placement) = self.placement.resolve(monitor_width, prefs, false);
        let options = OverlayOptions {
            placement: Some(placement),
            level: self.level,
            keys: self.keys,
            input: self.input,
            prewarm: true,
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

/// Typed actions emitted by shell components to drive compositor or shell-host behavior.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    ToggleLauncher { route: String },
    OpenLauncherSettings,
    ToggleDnd,
    DismissNotification { all: bool },
    InvokeNotification,
    OpenHokum(HokumSection),
    SendTestNotification,
    SpawnCommand(String),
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
}

impl SurfaceContext {
    /// Returns `true` if the named surface is currently visible.
    #[must_use]
    pub fn is_surface_visible(&self, id: &str) -> bool {
        self.visible_surfaces.contains(id)
    }

    /// Resolves the logical width of the currently focused monitor.
    #[must_use]
    pub fn monitor_width(&self) -> f32 {
        monitor_logical_width(&self.snapshot.hyprland)
    }
}

/// Extracts the focused monitor's logical width from a [`HyprlandSnapshot`], falling back to
/// `1440.0` when disconnected.
#[must_use]
pub fn monitor_logical_width(hypr: &HyprlandSnapshot) -> f32 {
    hypr.focused_monitor()
        .map_or(DEFAULT_MONITOR_WIDTH, |m| m.logical_size().0)
}

/// Rune state container hosted inside each overlay surface.
///
/// Separating the boxed [`ShellComponent`] from [`SurfaceContext`] and [`ShellDispatcher`] lets
/// every component render and emit actions cleanly on one concrete Rune state type.
pub struct SurfaceHost {
    pub component: Box<dyn ShellComponent>,
    pub ctx: SurfaceContext,
    pub dispatcher: ShellDispatcher,
}

impl SurfaceHost {
    /// Emits a [`ShellAction`] through the host runtime dispatcher.
    pub fn dispatch(&self, action: ShellAction) {
        self.dispatcher.dispatch(action);
    }
}

/// Modular desktop shell component (Quickshell `PanelWindow` / module equivalent).
pub trait ShellComponent: Send + 'static {
    /// Declares this component's layer-shell surface placement, sizing, and input policies.
    fn spec(&self) -> SurfaceSpec;

    /// Renders this component's Rune element tree from the latest reactive [`SurfaceContext`].
    fn view(&self, ctx: &SurfaceContext, cx: &mut Cx<SurfaceHost>) -> El;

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
