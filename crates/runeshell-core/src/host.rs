//! Multi-surface Wayland layer-shell daemon host built on a single warm Rune `App`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use rune::{
    App, AppHandle, AppSpec, DisplayTarget, ExclusiveZone, KeyEvent, KeyPolicy, NativeDisplayId,
    OverlayHandle, OverlayInput, OverlayPlacement, OverlaySpec, Tx, WaylandLayer, el,
};
use runeshell_ipc::{
    OmarchyCompatError, OmarchyCompatReply, OmarchyCompatServer, Request, Response, bind_listener,
    default_omarchy_compat_socket_path, default_socket_path, read_request, sd_notify_ready,
    sd_notify_stopping, write_response,
};
use runeshell_luau::{
    ExtensionKind, ExtensionManager, LuauError, ManifestSource, ModalCtx, ModalKeyPolicy,
};
use runeshell_services::{
    BackgroundState, BarBackground, BarPosition, BarZone, HyprlandClientInfo, IdleMonitorCallbacks,
    LiveOmarchyDisk, PolkitPromptKind, ServiceHub, ServiceSlice, ShellSnapshot, ShellTheme,
    SliceRevisions,
};
use startmenu_app::{
    EmbeddedLauncherConfig, LAUNCHER_OVERLAY_NAMESPACE, LauncherOverlayHandle, mount_overlay,
    settings::{
        SettingsChangedHook, SettingsPage, SettingsWindowHandle, ShellSettingsHost,
        open_settings_window_with_host,
    },
    state::EmbeddedCallbacks,
};
use startmenu_omarchy::OpenWindow;
use startmenu_style::{LauncherSettings, LiveHyprlandBorder};

use crate::APP_ID;
use crate::background_layer::BackgroundLayerManager;
use crate::cutout::DisplayCutouts;
use crate::luau_host::{
    ExtensionEventGuard, ExtensionHotReloadGuard, LUAU_HUD_SURFACE_ID, LUAU_MODAL_SURFACE_ID,
    LUAU_PANEL_SURFACE_ID, RealHostBridge, spawn_extension_hot_reload,
    wire_service_events_to_bridge, wire_service_events_to_extensions,
};
use crate::omarchy_compat::{
    BackgroundThemeTransitionRequest, OmarchyCompatBackend, OmarchyCompatRouter,
    find_bar_layout_entry, legacy_extension_alias, resolve_canonical_extension_id,
};
use crate::overlay_host::{
    BarAnchorRegistry, BarHitTarget, BarSection, FOCUS_PRIME_DURATION, KeyboardPanelSpec,
    LogicalRect, PopoutKind, PopupCardSpec, PopupCoordinator, TOOLTIP_BORDER_WIDTH, TooltipManager,
    TooltipRequest, bar_surface_origin, bar_zone_to_section, display_target_for_output,
    fallback_anchor_for_section, translate_bar_rect_to_monitor_with_bleed,
};
use crate::session_lock::NativeSessionLocker;
use crate::settings_host::{RuntimeShellSettings, ShellControllerSettingsHost};
use crate::surface::{
    ActiveModal, ActiveModalState, BarEdge, OutputChangeEvent, OutputInfo, ShellAction,
    ShellComponent, ShellDispatcher, ShellPrefs, SurfaceContext, SurfaceHost, SurfacePlacement,
    SurfaceSpec, SurfaceSummary, monitor_logical_size, output_event_from_rune_display_event,
    output_info_from_rune_display,
};

/// Canonical surface and IPC identifier for the in-process embedded Start Menu launcher.
pub const LAUNCHER_SURFACE_ID: &str = "launcher";
/// Surface ID of the native notification toast overlay mounted by [`ShellHost`].
pub const NOTIFICATION_TOAST_SURFACE_ID: &str = "notifications-toast";
/// Canonical extension ID of the first-party Notification Center bar & panel extension.
pub const NOTIFICATION_CENTER_EXTENSION_ID: &str = "runeshell.notifications";

/// Reactive [`ServiceSlice`]s that require pushing updates into the embedded Start Menu overlay
/// (explicitly excluding 1s [`ServiceSlice::Clock`] ticks so the launcher never wakes on clock ticks).
const LAUNCHER_SYNC_SLICES: &[ServiceSlice] = &[
    ServiceSlice::Theme,
    ServiceSlice::Geometry,
    ServiceSlice::Config,
    ServiceSlice::Hyprland,
];

/// Factory producing a per-monitor bar [`ShellComponent`] for each connected Wayland output.
pub type BarComponentFactory = Arc<dyn Fn(&OutputInfo) -> Box<dyn ShellComponent> + Send + Sync>;

/// Monitor-aware callback syncing rendered `(owner_id, tooltip_text)` entries into
/// [`TooltipManager`].
pub type TooltipSyncHook = Arc<dyn Fn(Option<u32>, &[(String, String)]) + Send + Sync>;

/// Returns the Omarchy `bar-off` toggle file path (`$XDG_STATE_HOME/omarchy/toggles/bar-off` or
/// `$HOME/.local/state/omarchy/toggles/bar-off`).
#[must_use]
pub fn bar_off_state_path() -> PathBuf {
    let base = env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("omarchy/toggles/bar-off")
}

/// Returns `true` if the `bar-off` state toggle file exists at `path`.
#[must_use]
pub fn is_bar_off_at(path: &Path) -> bool {
    path.exists()
}

/// Creates or removes the `bar-off` toggle file at `path`.
///
/// # Errors
/// Returns an I/O error if parent directories or the toggle file cannot be updated.
pub fn set_bar_off_at(path: &Path, hidden: bool) -> std::io::Result<()> {
    if hidden {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, b"")
    } else if path.exists() {
        fs::remove_file(path)
    } else {
        Ok(())
    }
}

/// Computes the effective pointer input policy for a bar surface given fullscreen coverage and
/// whether a bar drag gesture is currently active.
#[must_use]
pub const fn effective_bar_input(
    base_input: OverlayInput,
    under_fullscreen: bool,
    bar_drag_active: bool,
) -> OverlayInput {
    if under_fullscreen && !bar_drag_active {
        OverlayInput::None
    } else {
        base_input
    }
}

/// Computes the effective pointer input policy for a bar surface given fullscreen coverage,
/// active bar drag state, and transparent shadow/glow bleed (`shadow_bleed` in logical pixels).
///
/// When `shadow_bleed > 0.0` and the bar is not in fullscreen passthrough (`OverlayInput::None`),
/// switches `OverlayInput::All` to `OverlayInput::Regions` so pointer input hits only the bar
/// strip while clicks and hover pass straight through the transparent shadow bleed zone.
#[must_use]
pub fn effective_bar_input_with_bleed(
    base_input: OverlayInput,
    under_fullscreen: bool,
    bar_drag_active: bool,
    shadow_bleed: f32,
) -> OverlayInput {
    let effective = effective_bar_input(base_input, under_fullscreen, bar_drag_active);
    if shadow_bleed.is_finite() && shadow_bleed > 0.0 && effective == OverlayInput::All {
        OverlayInput::Regions
    } else {
        effective
    }
}

struct MountedSurface {
    id: String,
    spec: SurfaceSpec,
    uses_dynamic_bar_thickness: bool,
    wants_clock_ticks: bool,
    handle: OverlayHandle<SurfaceHost>,
    visible: Arc<AtomicBool>,
    monitor_global_id: Mutex<Option<u32>>,
    monitor_name: Mutex<Option<String>>,
    last_display: Mutex<DisplayTarget>,
    last_size: Mutex<(f32, f32)>,
    last_input: Mutex<OverlayInput>,
    last_placement: Mutex<Option<OverlayPlacement>>,
    last_wayland_layer: Mutex<WaylandLayer>,
    last_exclusive_zone: Mutex<ExclusiveZone>,
    last_span_edge: Mutex<bool>,
}

fn bar_edge_from_position(pos: BarPosition) -> BarEdge {
    match pos {
        BarPosition::Top => BarEdge::Top,
        BarPosition::Bottom => BarEdge::Bottom,
        BarPosition::Left => BarEdge::Left,
        BarPosition::Right => BarEdge::Right,
    }
}

fn bar_default_thickness(edge: BarEdge, font_scale: f32) -> f32 {
    if edge.is_horizontal() {
        (30.0 * font_scale).round()
    } else {
        (32.0 * font_scale).round()
    }
}

fn bar_uses_dynamic_thickness(placement: SurfacePlacement, snapshot: &ShellSnapshot) -> bool {
    let font_scale = snapshot.style.font_scale();
    match placement {
        SurfacePlacement::Bar { edge, height, .. } => {
            let bar_edge = BarEdge::from_screen_edge(edge);
            (height - bar_default_thickness(bar_edge, font_scale)).abs() < 0.5
                || (height - bar_default_thickness(bar_edge, 1.0)).abs() < 0.5
        }
        SurfacePlacement::BarEdge {
            edge, thickness, ..
        } => {
            (thickness - bar_default_thickness(edge, font_scale)).abs() < 0.5
                || (thickness - bar_default_thickness(edge, 1.0)).abs() < 0.5
        }
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ResolvedMonitor {
    name: Option<String>,
    global_id: Option<u32>,
    size: (f32, f32),
}

fn is_valid_monitor_size(width: f32, height: f32) -> bool {
    width.is_finite() && height.is_finite() && width >= 320.0 && height >= 240.0
}

/// Heterogeneous surface kinds managed uniformly by [`ShellController`] (`WI-07`).
#[derive(Clone)]
enum MountedSurfaceKind {
    Component(Arc<MountedSurface>),
    Launcher(LauncherOverlayHandle),
}

impl MountedSurfaceKind {
    fn id(&self) -> &str {
        match self {
            Self::Component(s) => &s.id,
            Self::Launcher(_) => LAUNCHER_SURFACE_ID,
        }
    }

    fn namespace(&self) -> &'static str {
        match self {
            Self::Component(s) => s.spec.namespace,
            Self::Launcher(_) => LAUNCHER_OVERLAY_NAMESPACE,
        }
    }

    fn is_visible(&self) -> bool {
        match self {
            Self::Component(s) => s.visible.load(Ordering::Acquire),
            Self::Launcher(h) => h.is_visible(),
        }
    }
}

/// Runtime controller coordinating mounted Wayland overlays, embedded Start Menu launcher,
/// Unified Interactive Shell Settings window, multi-monitor `wl_output` hotplug, native Wayland
/// layer/exclusive-zone updates, `bar-off`, fullscreen passthrough, tooltips, and popups.
pub struct ShellController {
    app: AppHandle<()>,
    hub: ServiceHub,
    prefs: Mutex<ShellPrefs>,
    surfaces: Mutex<BTreeMap<String, MountedSurfaceKind>>,
    outputs: Mutex<BTreeMap<u32, OutputInfo>>,
    bar_factory: Option<BarComponentFactory>,
    bar_hidden: AtomicBool,
    bar_off_path: PathBuf,
    fullscreen_monitors: Mutex<BTreeSet<String>>,
    bar_drag_active: AtomicBool,
    cutouts: DisplayCutouts,
    socket_label: String,
    socket_path_display: String,
    tooltips: Arc<Mutex<Option<Arc<TooltipManager>>>>,
    popups: Arc<Mutex<PopupCoordinator>>,
    active_modal: ActiveModalState,
    modal_open_gen: AtomicU64,
    bar_anchors: Arc<BarAnchorRegistry>,
    dispatcher: Mutex<Option<ShellDispatcher>>,
    settings_window: Arc<Mutex<Option<SettingsWindowHandle>>>,
    runtime_settings: Arc<Mutex<RuntimeShellSettings>>,
    last_launcher_slices: Mutex<Option<SliceRevisions>>,
    extensions: Option<Arc<Mutex<ExtensionManager>>>,
    luau_bridge: Option<Arc<RealHostBridge>>,
    hot_reload: Mutex<Option<ExtensionHotReloadGuard>>,
    service_events: Mutex<Option<ExtensionEventGuard>>,
    background_layer: Mutex<Option<BackgroundLayerManager>>,
    last_synced_bg: Mutex<Option<(Option<PathBuf>, bool, u64)>>,
    session_locker: NativeSessionLocker,
    omarchy_compat_server: Mutex<Option<OmarchyCompatServer>>,
    osd_open: AtomicBool,
    nightlight_enabled: AtomicBool,
    notification_toast_monitor: Mutex<Option<ResolvedMonitor>>,
    notification_keyboard_mode: AtomicBool,
    notification_expanded: AtomicBool,
}

impl ShellController {
    /// Returns the set of currently visible surface IDs (including `"launcher"` when visible).
    #[must_use]
    pub fn visible_set(&self) -> BTreeSet<String> {
        let guard = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .filter(|(_, surface)| surface.is_visible())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Returns serializable summaries of all mounted surfaces (including embedded `"launcher"`).
    #[must_use]
    pub fn summaries(&self) -> Vec<SurfaceSummary> {
        let guard = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .values()
            .map(|surface| SurfaceSummary {
                id: surface.id().to_owned(),
                namespace: surface.namespace().to_owned(),
                visible: surface.is_visible(),
            })
            .collect()
    }

    /// Returns a cloned handle to the embedded Start Menu launcher if mounted in-process.
    #[must_use]
    pub fn launcher_handle(&self) -> Option<LauncherOverlayHandle> {
        let guard = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.get(LAUNCHER_SURFACE_ID) {
            Some(MountedSurfaceKind::Launcher(handle)) => Some(handle.clone()),
            _ => None,
        }
    }

    /// Returns a snapshot of all currently tracked Wayland outputs.
    #[must_use]
    pub fn outputs(&self) -> BTreeMap<u32, OutputInfo> {
        self.outputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns `true` if `bar-off` hiding is currently active.
    #[must_use]
    pub fn is_bar_hidden(&self) -> bool {
        self.bar_hidden.load(Ordering::Acquire)
    }

    /// Returns `true` if floating bar mode is currently active.
    #[must_use]
    pub fn is_bar_floating(&self) -> bool {
        self.prefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .floating_bar
    }

    /// Updates floating bar mode and refreshes mounted bar surfaces and native exclusive zones.
    pub fn set_bar_floating(&self, floating: bool) {
        {
            let mut prefs = self
                .prefs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            prefs.floating_bar = floating;
        }
        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
    }

    /// Returns the bar widget ID currently owning an active popup or panel, if any.
    #[must_use]
    pub fn active_popout_owner(&self) -> Option<String> {
        self.popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned)
    }

    /// Returns the effective active popout owner rendered by `StatusBar`, highlighting the
    /// launcher trigger button whenever the in-process embedded Start Menu is open.
    #[must_use]
    pub fn effective_active_popout_owner(&self) -> Option<String> {
        self.active_popout_owner().or_else(|| {
            self.is_launcher_visible()
                .then(|| LAUNCHER_SURFACE_ID.to_owned())
        })
    }

    /// Returns the shared [`RuntimeShellSettings`] handle for inspection or live updates.
    #[must_use]
    pub fn runtime_settings(&self) -> Arc<Mutex<RuntimeShellSettings>> {
        Arc::clone(&self.runtime_settings)
    }

    /// Returns `true` if the embedded Start Menu launcher is currently visible.
    #[must_use]
    pub fn is_launcher_visible(&self) -> bool {
        self.launcher_handle()
            .is_some_and(|handle| handle.is_visible())
    }

    /// Computes the effective top inset for `LauncherLayout::StartMenu` from the mounted top bar
    /// height + Hyprland `gaps_out` (or the custom pixel override when `top_inset_auto` is false).
    #[must_use]
    pub fn compute_launcher_top_inset(&self, snapshot: &ShellSnapshot) -> f32 {
        let rt = self
            .runtime_settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !rt.top_inset_auto {
            return rt.top_inset_px.max(0.0);
        }
        let bar_height = self.active_top_bar_height(snapshot);
        let gaps_out = if snapshot.geometry.gaps_out.is_finite() {
            snapshot.geometry.gaps_out.max(0.0)
        } else {
            5.0
        };
        (bar_height + gaps_out).max(0.0)
    }

    fn active_top_bar_height(&self, snapshot: &ShellSnapshot) -> f32 {
        let guard = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for kind in guard.values() {
            if let MountedSurfaceKind::Component(surface) = kind
                && surface.spec.placement.is_bar()
            {
                let mon_name = surface
                    .monitor_name
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let adjusted = self.adjusted_placement_for_snapshot(
                    surface.spec.placement,
                    snapshot,
                    mon_name.as_deref(),
                    surface.uses_dynamic_bar_thickness,
                );
                match adjusted {
                    SurfacePlacement::Bar { height, .. }
                        if height.is_finite() && height > 0.0 && height < 200.0 =>
                    {
                        return height;
                    }
                    SurfacePlacement::BarEdge {
                        edge, thickness, ..
                    } if edge.is_horizontal()
                        && thickness.is_finite()
                        && thickness > 0.0
                        && thickness < 200.0 =>
                    {
                        return thickness;
                    }
                    _ => {}
                }
            }
        }
        (30.0 * snapshot.style.font_scale()).round()
    }

    /// Synchronizes all surfaces, tooltips, and the embedded launcher after a Unified Settings
    /// mutation.
    pub(crate) fn sync_after_settings_change(&self, snapshot: &ShellSnapshot) {
        if let Some(tt) = self.tooltip_manager() {
            tt.set_style(
                snapshot.theme.look.clone(),
                TOOLTIP_BORDER_WIDTH,
                snapshot.geometry.corner_radius.max(0.0),
            );
        }
        self.sync_all_surfaces(snapshot);
        self.sync_launcher_from_snapshot_inner(snapshot, true);
    }

    /// Triggers an in-process menu refresh on the embedded Start Menu overlay.
    pub(crate) fn refresh_embedded_launcher(&self) {
        if let Some(launcher) = self.launcher_handle() {
            launcher.refresh();
        }
    }

    /// Unpins `id` on the embedded Start Menu overlay if mounted.
    pub(crate) fn unpin_embedded_launcher_item(&self, id: &str) -> bool {
        if let Some(launcher) = self.launcher_handle() {
            launcher.unpin(id.to_owned());
            true
        } else {
            false
        }
    }

    /// Pushes live theme, Hyprland active border, `top_inset`, and open windows into the embedded
    /// [`LauncherOverlayHandle`], gated by [`SliceRevisions`] so unrelated ticks (such as 1s
    /// [`ServiceSlice::Clock`] updates) do zero disk I/O or IPC work.
    pub fn sync_launcher_from_snapshot(&self, snapshot: &ShellSnapshot) {
        self.sync_launcher_from_snapshot_inner(snapshot, false);
    }

    fn sync_launcher_from_snapshot_inner(&self, snapshot: &ShellSnapshot, force: bool) {
        let Some(launcher) = self.launcher_handle() else {
            return;
        };

        let (theme_or_geom_changed, inset_changed, hyprland_changed) = {
            let mut guard = self
                .last_launcher_slices
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = *guard;
            *guard = Some(snapshot.slices);
            if force {
                (true, true, true)
            } else if let Some(prev_slices) = prev {
                (
                    snapshot
                        .slices
                        .any_changed(&prev_slices, &[ServiceSlice::Theme, ServiceSlice::Geometry]),
                    snapshot.slices.any_changed(
                        &prev_slices,
                        &[ServiceSlice::Config, ServiceSlice::Geometry],
                    ),
                    snapshot
                        .slices
                        .any_changed(&prev_slices, &[ServiceSlice::Hyprland]),
                )
            } else {
                (true, true, true)
            }
        };

        if inset_changed {
            let top_inset = self.compute_launcher_top_inset(snapshot);
            launcher.set_top_inset(top_inset);
        }

        if theme_or_geom_changed {
            let border = hyprland_border_from_geometry(&snapshot.geometry);
            let launcher_for_theme = launcher.clone();
            self.hub.spawn_blocking(move || {
                let disk = LiveOmarchyDisk::read_live();
                let (omarchy_slug, omarchy_colors_toml) = match disk {
                    Some(d) => (d.slug, d.colors_toml),
                    None => (None, None),
                };
                launcher_for_theme.apply_shell_theme(
                    omarchy_slug,
                    omarchy_colors_toml,
                    border,
                    None,
                );
            });
        }

        if hyprland_changed && let Some(client) = self.hub.hyprland_client().cloned() {
            let launcher_for_wins = launcher;
            self.hub.spawn_blocking(move || {
                if let Ok(clients) = client.clients() {
                    let open_windows = convert_hyprland_clients_to_open_windows(&clients);
                    launcher_for_wins.apply_open_windows(open_windows);
                }
            });
        }
    }

    /// Builds the live [`SettingsChangedHook`] wired to Appearance settings edits so launcher
    /// preferences, `ServiceHub` theme tokens, tooltips, and all mounted bar/panel surfaces
    /// refresh immediately on change.
    pub(crate) fn appearance_settings_changed_hook(self: &Arc<Self>) -> SettingsChangedHook {
        let launcher_opt = self.launcher_handle();
        let hub_for_settings = self.hub.clone();
        let ctrl_for_settings = Arc::downgrade(self);
        Arc::new(move |next: &LauncherSettings| {
            if let Some(launcher) = &launcher_opt {
                launcher.apply_settings(next.clone());
            }
            hub_for_settings.reload_theme();
            if let Some(ctrl) = ctrl_for_settings.upgrade() {
                let snap = hub_for_settings.snapshot();
                ctrl.sync_after_settings_change(&snap);
            }
        })
    }

    /// Opens (or focuses) the Unified Interactive Shell Settings window (`WI-08`) on the Rune UI
    /// thread, dismissing launcher and popouts first for clean focus handoff.
    pub fn open_unified_settings(self: &Arc<Self>, page_arg: Option<&str>) {
        self.dismiss_overlays_for_settings();
        let page = page_arg
            .and_then(SettingsPage::parse)
            .unwrap_or(SettingsPage::Appearance);

        let slot = Arc::clone(&self.settings_window);
        let on_changed = self.appearance_settings_changed_hook();
        let settings_host: Arc<dyn ShellSettingsHost> = Arc::new(ShellControllerSettingsHost::new(
            Arc::downgrade(self),
            self.hub.clone(),
            self.extensions.clone(),
            Arc::clone(&self.runtime_settings),
            self.socket_path_display.clone(),
        ));

        self.app.update(move |_, _| {
            open_settings_window_with_host(&slot, on_changed, settings_host, page);
        });
    }

    fn dismiss_overlays_for_settings(&self) {
        self.hide_embedded_launcher_only();
        self.dismiss_popouts_and_panels();
        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
    }

    /// Dismisses any open `QuickPanel`, `PopupCoordinator` popout, active Luau modal, and floating
    /// tooltip so the embedded launcher or Settings opens cleanly without overlapping chrome.
    fn dismiss_popouts_and_panels(&self) {
        self.close_active_modal(None, "replaced");
        self.dismiss_non_modal_popouts_and_panels();
    }

    /// Dismisses bar popouts, `QuickPanel`, and floating tooltips without touching the active modal
    /// (used internally by `open_modal` before closing any previous modal).
    fn dismiss_non_modal_popouts_and_panels(&self) {
        let now = Instant::now();
        if let Some(tt) = self.tooltip_manager() {
            let _ = tt.dismiss(now, false);
        }
        self.popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        if self.is_notification_keyboard_mode() {
            let _ = self.set_notification_keyboard_mode(false);
        }
        let non_bar_components: Vec<Arc<MountedSurface>> = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter_map(|kind| match kind {
                MountedSurfaceKind::Component(s)
                    if !s.spec.placement.is_bar()
                        && s.id != LUAU_HUD_SURFACE_ID
                        && s.id != LUAU_MODAL_SURFACE_ID
                        && s.id != NOTIFICATION_TOAST_SURFACE_ID =>
                {
                    Some(Arc::clone(s))
                }
                _ => None,
            })
            .collect();
        for surface in non_bar_components {
            if surface.visible.swap(false, Ordering::AcqRel) {
                if surface.spec.keys.takes_keys() {
                    surface.handle.release_keys();
                }
                surface.handle.hide();
            }
        }
    }

    /// Hides the embedded launcher (releasing exclusive keys) when another panel or popout opens.
    fn hide_embedded_launcher_only(&self) -> bool {
        if let Some(launcher) = self.launcher_handle() {
            return launcher.hide();
        }
        false
    }

    /// Shows the embedded Start Menu launcher on `route`, enforcing mutual exclusion against open
    /// panels and popouts first.
    pub fn show_launcher_route(&self, route: &str) -> bool {
        let Some(launcher) = self.launcher_handle() else {
            return false;
        };
        self.dismiss_popouts_and_panels();
        launcher.show_route(route.to_owned());
        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
        true
    }

    /// Toggles the embedded Start Menu launcher on `route`, enforcing mutual exclusion when opening.
    /// Returns `Some(now_visible)` when mounted in-process, or `None` if embedded launcher is absent.
    pub fn toggle_launcher_route(&self, route: &str) -> Option<bool> {
        let launcher = self.launcher_handle()?;
        if launcher.is_visible() {
            launcher.hide();
            let snap = self.hub.snapshot();
            self.sync_all_surfaces(&snap);
            Some(false)
        } else {
            self.dismiss_popouts_and_panels();
            launcher.show_route(route.to_owned());
            let snap = self.hub.snapshot();
            self.sync_all_surfaces(&snap);
            Some(true)
        }
    }

    fn component_surfaces(&self) -> Vec<Arc<MountedSurface>> {
        self.surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter_map(|kind| match kind {
                MountedSurfaceKind::Component(s) => Some(Arc::clone(s)),
                MountedSurfaceKind::Launcher(_) => None,
            })
            .collect()
    }

    /// Returns the shared floating [`TooltipManager`] if mounted.
    #[must_use]
    pub fn tooltip_manager(&self) -> Option<Arc<TooltipManager>> {
        self.tooltips
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Dynamically mounts a [`ShellComponent`] onto the warm Rune `App` at runtime, targeting
    /// `display` (e.g. `DisplayTarget::Native(NativeDisplayId::Wayland(global_name))`).
    ///
    /// # Errors
    /// Returns an error if a surface with `id` is already mounted.
    pub fn mount_component(
        &self,
        id: String,
        component: Box<dyn ShellComponent>,
        display: DisplayTarget,
        monitor: Option<&OutputInfo>,
    ) -> Result<(), String> {
        {
            let guard = self
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.contains_key(&id) {
                return Err(format!("surface `{id}` is already mounted"));
            }
        }

        let spec = component.spec();
        let wants_clock_ticks = component.wants_clock_ticks();
        let snap = self.hub.snapshot();
        let prefs = self
            .prefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let visible_surfaces = self.visible_set();
        let bar_hidden = self.bar_hidden.load(Ordering::Acquire);
        let active_popout_owner = self.effective_active_popout_owner();
        let (passthrough_enabled, floating_margins) = {
            let rt = self
                .runtime_settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                rt.fullscreen_passthrough,
                (rt.floating_margin_x, rt.floating_margin_y),
            )
        };

        let monitor_name = monitor
            .map(|m| m.connector_name.clone())
            .or_else(|| snap.hyprland.focused_monitor().map(|m| m.name.clone()));
        let monitor_global_id = monitor.map(|m| m.global_name);
        let monitor_size = monitor
            .map(OutputInfo::logical_size)
            .unwrap_or_else(|| monitor_logical_size(&snap.hyprland));

        let under_fullscreen = monitor_name
            .as_deref()
            .is_some_and(|name| self.is_monitor_fullscreen(name));
        let drag_active = self.bar_drag_active.load(Ordering::Acquire);
        let bar_bleed = snap.theme.effects.for_bar().max_bleed_px();
        let effective_input = if spec.placement.is_bar() {
            effective_bar_input_with_bleed(
                spec.input,
                under_fullscreen && passthrough_enabled,
                drag_active,
                bar_bleed,
            )
        } else {
            spec.input
        };

        let uses_dynamic_bar_thickness = bar_uses_dynamic_thickness(spec.placement, &snap);
        let placement = self.adjusted_placement_for_snapshot(
            spec.placement,
            &snap,
            monitor_name.as_deref(),
            uses_dynamic_bar_thickness,
        );
        let (size, mut options) = spec.overlay_options_for_size(monitor_size, &prefs);
        let bleed = if placement.is_bar() { bar_bleed } else { 0.0 };
        let (adj_size, adj_place) = placement.resolve_with_bleed(monitor_size, &prefs, bleed);
        options.display = display.clone();
        options.placement = Some(adj_place);
        options.input = effective_input;

        let should_show = spec.visible_on_start && !(spec.placement.is_bar() && bar_hidden);
        let wayland_layer = spec.wayland_layer();
        let exclusive_zone =
            spec.wayland_exclusive_zone_for(&placement, &prefs, should_show, bar_hidden);
        let span_edge = placement.span_edge();

        let dispatcher = self
            .dispatcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_else(ShellDispatcher::noop);

        let namespace = spec.namespace;
        let fit_height = spec.fit_height;
        let host_state = SurfaceHost {
            component,
            ctx: SurfaceContext {
                surface_id: spec.id,
                snapshot: snap.clone(),
                prefs: prefs.clone(),
                visible_surfaces,
                preview_mode: false,
                socket_label: self.socket_label.clone(),
                monitor_name: monitor_name.clone(),
                monitor_global_id,
                monitor_size,
                floating_margins,
                bar_hidden,
                under_fullscreen,
                active_popout_owner,
                elapsed_secs: 0.0,
            },
            dispatcher,
            animation_waker: None,
            animation_armed: AtomicBool::new(false),
        };

        let handle = self.app.overlay(move || {
            let mut configured = OverlaySpec::new(namespace, adj_size, render_surface)
                .options(options)
                .wayland_layer(wayland_layer)
                .exclusive_zone(exclusive_zone)
                .span_edge(span_edge)
                .setup(setup_surface)
                .poll(poll_surface)
                .on_key(handle_surface_key);
            if fit_height {
                configured = configured.fit_content_height();
            }
            (configured, host_state)
        });

        let visible = Arc::new(AtomicBool::new(should_show));
        if should_show {
            handle.show();
            if spec.keys.takes_keys() {
                handle.request_keys();
            }
        }

        let mounted = Arc::new(MountedSurface {
            id: id.clone(),
            spec,
            uses_dynamic_bar_thickness,
            wants_clock_ticks,
            handle,
            visible,
            monitor_global_id: Mutex::new(monitor_global_id),
            monitor_name: Mutex::new(monitor_name),
            last_display: Mutex::new(display),
            last_size: Mutex::new(if adj_size.0 > 0.0 { adj_size } else { size }),
            last_input: Mutex::new(effective_input),
            last_placement: Mutex::new(Some(adj_place)),
            last_wayland_layer: Mutex::new(wayland_layer),
            last_exclusive_zone: Mutex::new(exclusive_zone),
            last_span_edge: Mutex::new(span_edge),
        });

        self.surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, MountedSurfaceKind::Component(mounted));

        self.sync_all_surfaces(&snap);
        Ok(())
    }

    /// Unmounts and closes a dynamically mounted surface by `id`.
    pub fn unmount_surface(&self, id: &str) -> bool {
        let removed = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        let Some(kind) = removed else {
            return false;
        };

        match kind {
            MountedSurfaceKind::Component(surface) => {
                surface.visible.store(false, Ordering::Release);
                surface.handle.close();
            }
            MountedSurfaceKind::Launcher(launcher) => {
                launcher.close();
            }
        }
        true
    }

    /// Dynamically updates [`OverlayInput`] (`None` / `Regions` / `All`) on a mounted surface or
    /// HUD overlay.
    ///
    /// # Errors
    /// Returns an error if `id` is not mounted or is not a component overlay.
    pub fn set_surface_input(&self, id: &str, input: OverlayInput) -> Result<(), String> {
        let surface = {
            let guard = self
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.get(id) {
                Some(MountedSurfaceKind::Component(s)) => Arc::clone(s),
                Some(MountedSurfaceKind::Launcher(_)) => {
                    return Err(format!(
                        "surface `{id}` does not support dynamic input overrides"
                    ));
                }
                None => return Err(format!("unknown surface `{id}`")),
            }
        };

        let changed = {
            let mut guard = surface
                .last_input
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != input {
                *guard = input;
                true
            } else {
                false
            }
        };
        if changed {
            surface.handle.set_input(input);
        }
        Ok(())
    }

    /// Sets fullscreen coverage for `monitor_name`, switching that monitor's bar overlay to
    /// `OverlayInput::None` (passthrough) when covered and no bar drag is active.
    pub fn set_monitor_fullscreen(&self, monitor_name: &str, fullscreen: bool) {
        let changed = {
            let mut guard = self
                .fullscreen_monitors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if fullscreen {
                guard.insert(monitor_name.to_owned())
            } else {
                guard.remove(monitor_name)
            }
        };
        if changed {
            let snap = self.hub.snapshot();
            self.sync_all_surfaces(&snap);
        }
    }

    /// Replaces the set of monitors currently covered by fullscreen windows (ready for
    /// `HyprlandSnapshot` fullscreen telemetry).
    pub fn sync_fullscreen_monitors(&self, fullscreen_connectors: BTreeSet<String>) {
        let changed = {
            let mut guard = self
                .fullscreen_monitors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard == fullscreen_connectors {
                false
            } else {
                *guard = fullscreen_connectors;
                true
            }
        };
        if changed {
            let snap = self.hub.snapshot();
            self.sync_all_surfaces(&snap);
        }
    }

    /// Marks whether an interactive bar drag gesture is currently active (suppressing fullscreen
    /// click passthrough until the drag finishes).
    pub fn set_bar_drag_active(&self, active: bool) {
        let prev = self.bar_drag_active.swap(active, Ordering::AcqRel);
        if prev != active {
            let snap = self.hub.snapshot();
            self.sync_all_surfaces(&snap);
        }
    }

    /// Sets global `bar-off` hidden state, optionally persisting the toggle file, updating native
    /// Wayland `ExclusiveZone` (`ExclusiveZone::None` when hidden), and hiding/showing bar surfaces.
    ///
    /// When unhiding, placement, size, and `ExclusiveZone` are synchronized *before* revealing bar
    /// surfaces so bars never flash a frame with stale edge/thickness geometry.
    pub fn set_bar_hidden(&self, hidden: bool, persist: bool) {
        self.bar_hidden.store(hidden, Ordering::Release);
        if persist && let Err(err) = set_bar_off_at(&self.bar_off_path, hidden) {
            tracing::warn!(
                path = %self.bar_off_path.display(),
                error = %err,
                "failed to persist bar-off toggle state"
            );
        }

        let snap = self.hub.snapshot();
        let bars: Vec<Arc<MountedSurface>> = self
            .component_surfaces()
            .into_iter()
            .filter(|s| s.spec.placement.is_bar())
            .collect();

        let show = !hidden;
        for bar in &bars {
            bar.visible.store(show, Ordering::Release);
            if !show {
                let mut last_zone = bar
                    .last_exclusive_zone
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *last_zone != ExclusiveZone::None {
                    *last_zone = ExclusiveZone::None;
                    bar.handle.set_exclusive_zone(ExclusiveZone::None);
                }
                bar.handle.hide();
            }
        }

        self.emit_extension_event(
            "bar.visibility",
            serde_json::json!({ "visible": show, "hidden": hidden }),
        );
        self.sync_all_surfaces(&snap);

        if show {
            for bar in &bars {
                bar.handle.show();
            }
        }
    }

    /// Enqueues a reactive topic event to `.luau` extensions via the serialized FIFO bridge
    /// worker (or a blocking task fallback when no [`RealHostBridge`] is attached) so events are
    /// never dropped on `try_lock()` contention and never deadlock on the caller's thread.
    fn emit_extension_event(&self, topic: &'static str, payload: serde_json::Value) {
        if let Some(bridge) = &self.luau_bridge {
            bridge.enqueue_event(topic, payload);
            return;
        }
        if let Some(ext_mgr) = &self.extensions {
            let ext_clone = Arc::clone(ext_mgr);
            self.hub.spawn_blocking(move || {
                let mut mgr = ext_clone
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = mgr.on_event(topic, payload);
            });
        }
    }

    /// Toggles global `bar-off` state and persists it to disk. Returns the new hidden state.
    pub fn toggle_bar_hidden(&self) -> bool {
        let next = !self.bar_hidden.load(Ordering::Acquire);
        self.set_bar_hidden(next, true);
        next
    }

    /// Synchronizes `bar-off` hidden state from disk (`~/.local/state/omarchy/toggles/bar-off`).
    pub fn sync_bar_hidden_from_disk(&self) -> bool {
        let hidden = is_bar_off_at(&self.bar_off_path);
        self.set_bar_hidden(hidden, false);
        hidden
    }

    /// Handles Wayland output hotplug and geometry change events from Rune's `App::on_displays`.
    pub fn handle_output_event(&self, event: OutputChangeEvent) {
        match event {
            OutputChangeEvent::Added(info) => {
                let gid = info.global_name;
                self.outputs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(gid, info.clone());

                if let Some(factory) = &self.bar_factory {
                    let bar_id = format!("bar:{gid}");
                    if self.has_component_surface(&bar_id) {
                        let snap = self.hub.snapshot();
                        self.sync_all_surfaces(&snap);
                    } else {
                        let component = factory(&info);
                        let display = DisplayTarget::Native(NativeDisplayId::Wayland(gid));
                        if let Err(err) =
                            self.mount_component(bar_id, component, display, Some(&info))
                        {
                            tracing::debug!(output = %info.connector_name, error = %err, "per-monitor bar already mounted");
                        }
                    }
                } else {
                    let snap = self.hub.snapshot();
                    self.sync_all_surfaces(&snap);
                }
            }
            OutputChangeEvent::Updated(info) => {
                self.outputs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(info.global_name, info);
                let snap = self.hub.snapshot();
                self.sync_all_surfaces(&snap);
            }
            OutputChangeEvent::Removed {
                global_name,
                connector_name,
            } => {
                self.outputs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&global_name);
                self.bar_anchors.clear_monitor_global_id(global_name);
                self.bar_anchors.clear_monitor(&connector_name);
                let dismissed_active = {
                    let mut popups = self
                        .popups
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    popups.clear_bar_targets_for_monitor(Some(global_name));
                    popups.dismiss_for_monitor(global_name).is_some()
                };
                if let Some(panel) = self.component_surface(LUAU_PANEL_SURFACE_ID) {
                    let mut gid_guard = panel
                        .monitor_global_id
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *gid_guard == Some(global_name) {
                        *gid_guard = None;
                    }
                    drop(gid_guard);
                    if dismissed_active {
                        let _ = self.set_surface_visible(LUAU_PANEL_SURFACE_ID, false);
                    }
                }
                let modal_on_removed_output = self.active_modal().is_some_and(|m| {
                    m.monitor_global_id == Some(global_name)
                        || m.monitor_name.as_deref() == Some(connector_name.as_str())
                });
                if let Some(modal) = self.component_surface(LUAU_MODAL_SURFACE_ID) {
                    let mut gid_guard = modal
                        .monitor_global_id
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *gid_guard == Some(global_name) {
                        *gid_guard = None;
                    }
                }
                if modal_on_removed_output {
                    self.close_active_modal(None, "replaced");
                }
                let toast_pinned_removed = {
                    let mut pinned = self
                        .notification_toast_monitor
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let matches_removed = pinned.as_ref().is_some_and(|m| {
                        m.global_id == Some(global_name)
                            || m.name.as_deref() == Some(connector_name.as_str())
                    });
                    if matches_removed {
                        *pinned = None;
                    }
                    matches_removed
                };
                let toast_surface_affected =
                    if let Some(toast) = self.component_surface(NOTIFICATION_TOAST_SURFACE_ID) {
                        let mut gid_guard = toast
                            .monitor_global_id
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let cleared_gid = *gid_guard == Some(global_name);
                        if cleared_gid {
                            *gid_guard = None;
                        }
                        drop(gid_guard);
                        let mut name_guard = toast
                            .monitor_name
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let cleared_name = name_guard.as_deref() == Some(connector_name.as_str());
                        if cleared_gid || cleared_name {
                            *name_guard = None;
                        }
                        cleared_gid || cleared_name
                    } else {
                        false
                    };
                let bar_id = format!("bar:{global_name}");
                let _ = self.unmount_surface(&bar_id);
                let snap = self.hub.snapshot();
                if (toast_pinned_removed || toast_surface_affected)
                    && !snap.notifications.active_toasts.is_empty()
                {
                    let mut resolved = self.resolve_target_monitor(&snap, None, None, None);
                    if resolved.global_id == Some(global_name)
                        || resolved.name.as_deref() == Some(connector_name.as_str())
                    {
                        let fallback_name = self
                            .outputs()
                            .values()
                            .next()
                            .map(|o| o.connector_name.clone());
                        if let Some(name) = fallback_name {
                            resolved = self.resolve_target_monitor(&snap, Some(&name), None, None);
                        } else {
                            resolved.global_id = None;
                            resolved.name = None;
                        }
                    }
                    if resolved.global_id.is_some() || resolved.name.is_some() {
                        *self
                            .notification_toast_monitor
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(resolved.clone());
                        self.update_notification_toast_target(&resolved);
                    }
                }
                self.sync_all_surfaces(&snap);
            }
        }
    }

    fn is_monitor_fullscreen(&self, connector: &str) -> bool {
        self.fullscreen_monitors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(connector)
    }

    /// Applies live `snapshot` bar edge (`config.bar.position`), font-scale base thickness
    /// (`style.font.base_size`), [`RuntimeShellSettings`] floating margins, and (when enabled)
    /// display cutout notch height adaptation to a [`SurfacePlacement`].
    #[must_use]
    pub fn adjusted_placement(
        &self,
        placement: SurfacePlacement,
        monitor_name: Option<&str>,
    ) -> SurfacePlacement {
        let snap = self.hub.snapshot();
        self.adjusted_placement_for_snapshot(placement, &snap, monitor_name, false)
    }

    /// Snapshot-aware bar placement resolver synchronizing live `config.bar.position`, font-scale
    /// base thickness (`30px` horizontal / `32px` vertical scaled by `snapshot.style.font_scale()`),
    /// floating margins, and display cutout floors.
    ///
    /// When `dynamic_thickness` is `false` and both `font_scale == 1.0` and orientation match the
    /// declared placement, custom non-default bar thicknesses (e.g. unit-test stubs) are preserved.
    #[must_use]
    pub fn adjusted_placement_for_snapshot(
        &self,
        placement: SurfacePlacement,
        snapshot: &ShellSnapshot,
        monitor_name: Option<&str>,
        dynamic_thickness: bool,
    ) -> SurfacePlacement {
        let (orig_edge, orig_thickness, was_bar_variant) = match placement {
            SurfacePlacement::Bar { edge, height, .. } => {
                (BarEdge::from_screen_edge(edge), height, true)
            }
            SurfacePlacement::BarEdge {
                edge, thickness, ..
            } => (edge, thickness, false),
            other => return other,
        };

        let rt = self
            .runtime_settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let live_edge = bar_edge_from_position(snapshot.config.bar.position);
        let font_scale = snapshot.style.font_scale();
        let orientation_changed = live_edge.is_horizontal() != orig_edge.is_horizontal();
        let is_standard_thickness = dynamic_thickness
            || (orig_thickness - bar_default_thickness(orig_edge, 1.0)).abs() < 0.5;
        let base_thickness = if is_standard_thickness || orientation_changed {
            bar_default_thickness(live_edge, font_scale)
        } else {
            orig_thickness
        };

        let final_thickness = if rt.display_cutouts_enabled
            && let Some(connector) = monitor_name
        {
            self.cutouts
                .effective_bar_size(connector, live_edge, base_thickness)
        } else {
            base_thickness
        };

        if was_bar_variant && live_edge.is_horizontal() {
            SurfacePlacement::Bar {
                edge: live_edge.to_screen_edge(),
                height: final_thickness,
                floating_margin_x: rt.floating_margin_x,
                floating_margin_y: rt.floating_margin_y,
            }
        } else {
            SurfacePlacement::BarEdge {
                edge: live_edge,
                thickness: final_thickness,
                floating_margin_x: rt.floating_margin_x,
                floating_margin_y: rt.floating_margin_y,
            }
        }
    }

    /// Computes the effective pointer input policy for a bar surface given live
    /// [`RuntimeShellSettings::fullscreen_passthrough`], fullscreen state, and bar shadow bleed.
    #[must_use]
    pub fn effective_bar_input_for_monitor(
        &self,
        base_input: OverlayInput,
        monitor_name: Option<&str>,
    ) -> OverlayInput {
        let passthrough = self
            .runtime_settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fullscreen_passthrough;
        let under_fullscreen = monitor_name.is_some_and(|name| self.is_monitor_fullscreen(name));
        let drag_active = self.bar_drag_active.load(Ordering::Acquire);
        let bar_bleed = self.hub.snapshot().theme.effects.for_bar().max_bleed_px();
        effective_bar_input_with_bleed(
            base_input,
            under_fullscreen && passthrough,
            drag_active,
            bar_bleed,
        )
    }

    /// Returns the shared [`PopupCoordinator`] synchronized with [`ShellController`] and
    /// `LuauPanelSurface`.
    #[must_use]
    pub fn popup_coordinator(&self) -> Arc<Mutex<PopupCoordinator>> {
        Arc::clone(&self.popups)
    }

    /// Returns the shared [`BarAnchorRegistry`] populated by rendered bar widgets and consumed
    /// when positioning anchored popouts and tooltips.
    #[must_use]
    pub fn bar_anchors(&self) -> Arc<BarAnchorRegistry> {
        Arc::clone(&self.bar_anchors)
    }

    /// Returns `true` if a Rust component surface with `id` is currently mounted.
    #[must_use]
    pub fn has_component_surface(&self, id: &str) -> bool {
        self.surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .is_some_and(|k| matches!(k, MountedSurfaceKind::Component(_)))
    }

    fn component_surface(&self, id: &str) -> Option<Arc<MountedSurface>> {
        self.surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .and_then(|kind| match kind {
                MountedSurfaceKind::Component(s) => Some(Arc::clone(s)),
                MountedSurfaceKind::Launcher(_) => None,
            })
    }

    fn resolve_target_monitor(
        &self,
        snap: &ShellSnapshot,
        requested_monitor: Option<&str>,
        pinned_global_id: Option<u32>,
        fallback_owner_id: Option<&str>,
    ) -> ResolvedMonitor {
        let outputs = self.outputs();
        let requested_name = requested_monitor
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "primary");

        let owner_anchor_hint = if pinned_global_id.is_none()
            && requested_name.is_none()
            && snap.hyprland.focused_monitor().is_none()
        {
            fallback_owner_id.and_then(|owner| self.bar_anchors.any_for_owner(owner))
        } else {
            None
        };

        let matched_output = if let Some(gid) = pinned_global_id {
            outputs.get(&gid).cloned()
        } else if let Some(name) = requested_name {
            outputs
                .values()
                .find(|info| info.connector_name == name)
                .cloned()
        } else if let Some(focused) = snap.hyprland.focused_monitor() {
            outputs
                .values()
                .find(|info| info.connector_name == focused.name)
                .cloned()
                .or_else(|| {
                    (outputs.len() == 1)
                        .then(|| outputs.values().next().cloned())
                        .flatten()
                })
        } else if let Some(hint) = &owner_anchor_hint {
            hint.monitor_global_id
                .and_then(|gid| outputs.get(&gid).cloned())
                .or_else(|| {
                    outputs
                        .values()
                        .find(|info| info.connector_name == hint.monitor_name)
                        .cloned()
                })
                .or_else(|| outputs.values().next().cloned())
        } else {
            outputs.values().next().cloned()
        };

        let resolved_name = matched_output
            .as_ref()
            .map(|o| o.connector_name.clone())
            .or_else(|| requested_name.map(str::to_owned))
            .or_else(|| snap.hyprland.focused_monitor().map(|m| m.name.clone()))
            .or_else(|| {
                owner_anchor_hint
                    .as_ref()
                    .filter(|h| h.monitor_name != "primary")
                    .map(|h| h.monitor_name.clone())
            });

        let resolved_global_id = matched_output
            .as_ref()
            .map(|o| o.global_name)
            .or(pinned_global_id)
            .or_else(|| owner_anchor_hint.as_ref().and_then(|h| h.monitor_global_id));

        let matched_hypr = resolved_name
            .as_deref()
            .and_then(|name| snap.hyprland.monitors.iter().find(|m| m.name == name))
            .or_else(|| {
                if requested_name.is_none() && pinned_global_id.is_none() {
                    snap.hyprland.focused_monitor()
                } else {
                    None
                }
            });

        let out_size = matched_output
            .as_ref()
            .map(OutputInfo::logical_size)
            .filter(|&(w, h)| is_valid_monitor_size(w, h));
        let hypr_size = matched_hypr
            .map(runeshell_services::HyprlandMonitor::logical_size)
            .filter(|&(w, h)| is_valid_monitor_size(w, h));

        let size = match (out_size, hypr_size, matched_hypr) {
            (Some(out), Some(hypr), Some(hm))
                if hm.scale.is_finite()
                    && hm.scale > 0.0
                    && hm.scale.fract().abs() > 0.01
                    && (out.0 >= out.1) == (hypr.0 >= hypr.1) =>
            {
                hypr
            }
            (Some(out), _, _) => out,
            (None, Some(hypr), _) => hypr,
            (None, None, _) => monitor_logical_size(&snap.hyprland),
        };

        ResolvedMonitor {
            name: resolved_name,
            global_id: resolved_global_id,
            size,
        }
    }

    /// Computes `(bar_edge, effective_bar_thickness, bar_clearance, floating, floating_margin_x,
    /// floating_margin_y, gaps_out)` for `monitor_name`.
    fn effective_bar_geometry(
        &self,
        snap: &ShellSnapshot,
        monitor_name: Option<&str>,
    ) -> (BarEdge, f32, f32, bool, f32, f32, f32) {
        let bar_edge = match snap.config.bar.position {
            BarPosition::Top => BarEdge::Top,
            BarPosition::Bottom => BarEdge::Bottom,
            BarPosition::Left => BarEdge::Left,
            BarPosition::Right => BarEdge::Right,
        };
        let font_scale = snap.style.font_scale();
        let base_thickness = if bar_edge.is_horizontal() {
            (30.0 * font_scale).round()
        } else {
            (32.0 * font_scale).round()
        };
        let rt = self
            .runtime_settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let effective_thickness = if rt.display_cutouts_enabled {
            monitor_name.map_or(base_thickness, |connector| {
                self.cutouts
                    .effective_bar_size(connector, bar_edge, base_thickness)
            })
        } else {
            base_thickness
        };
        let floating = self.is_bar_floating();
        let outer_margin = if floating {
            if bar_edge.is_horizontal() {
                rt.floating_margin_y.max(0.0)
            } else {
                rt.floating_margin_x.max(0.0)
            }
        } else {
            0.0
        };
        let bar_clearance = effective_thickness + outer_margin;
        let gaps_out = if snap.geometry.gaps_out.is_finite() {
            snap.geometry.gaps_out.max(0.0)
        } else {
            8.0
        };
        (
            bar_edge,
            effective_thickness,
            bar_clearance,
            floating,
            rt.floating_margin_x,
            rt.floating_margin_y,
            gaps_out,
        )
    }

    fn sync_bar_anchors_to_popups(
        &self,
        popups: &mut PopupCoordinator,
        resolved: &ResolvedMonitor,
    ) {
        for anchor in self
            .bar_anchors
            .anchors_for_monitor(resolved.name.as_deref(), resolved.global_id)
        {
            popups.register_bar_target(BarHitTarget {
                owner_id: anchor.owner_id,
                section: anchor.section,
                order: anchor.order,
                rect: anchor.rect,
                monitor_global_id: anchor.monitor_global_id.or(resolved.global_id),
                has_panel: anchor.has_panel,
            });
        }
    }

    fn update_luau_panel_target(&self, resolved: &ResolvedMonitor) {
        let Some(surface) = self.component_surface(LUAU_PANEL_SURFACE_ID) else {
            return;
        };
        *surface
            .monitor_global_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = resolved.global_id;
        *surface
            .monitor_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = resolved.name.clone();

        let target_display = display_target_for_output(resolved.global_id);
        let display_changed = {
            let mut last = surface
                .last_display
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *last != target_display {
                *last = target_display.clone();
                true
            } else {
                false
            }
        };
        if display_changed {
            surface.handle.set_display(target_display);
        }

        surface
            .handle
            .set_placement(Some(OverlayPlacement::FullScreen));

        let resized = {
            let mut last = surface
                .last_size
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if (last.0 - resolved.size.0).abs() > 0.5 || (last.1 - resolved.size.1).abs() > 0.5 {
                *last = resolved.size;
                true
            } else {
                false
            }
        };
        if resized {
            surface.handle.resize(resolved.size);
        }
    }

    fn update_notification_toast_target(&self, resolved: &ResolvedMonitor) {
        let Some(surface) = self.component_surface(NOTIFICATION_TOAST_SURFACE_ID) else {
            return;
        };
        *surface
            .monitor_global_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = resolved.global_id;
        *surface
            .monitor_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = resolved.name.clone();

        let target_display = display_target_for_output(resolved.global_id);
        let display_changed = {
            let mut last = surface
                .last_display
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *last != target_display {
                *last = target_display.clone();
                true
            } else {
                false
            }
        };
        if display_changed {
            surface.handle.set_display(target_display);
        }

        surface
            .handle
            .set_placement(Some(OverlayPlacement::FullScreen));

        let resized = {
            let mut last = surface
                .last_size
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if (last.0 - resolved.size.0).abs() > 0.5 || (last.1 - resolved.size.1).abs() > 0.5 {
                *last = resolved.size;
                true
            } else {
                false
            }
        };
        if resized {
            surface.handle.resize(resolved.size);
        }
    }

    /// Synchronizes the native [`NOTIFICATION_TOAST_SURFACE_ID`] overlay's zero-idle visibility
    /// and pinned Hyprland monitor whenever active notification toasts transition `0 -> >0` or
    /// `>0 -> 0`.
    ///
    /// - On `0 -> >0`: pins the focused Hyprland monitor (keeping it pinned until the stack
    ///   empties so cards never teleport mid-read) and calls `handle.show()` without taking
    ///   keyboard focus.
    /// - On `>0 -> 0`: releases keyboard focus if keyboard mode was active, clears the pinned
    ///   monitor, and calls `handle.hide()` immediately so Wayland unmaps the layer surface
    ///   (0% idle CPU/VRAM and direct scanout).
    pub fn sync_notification_toast_surface(&self, snap: &ShellSnapshot) {
        let should_show = !snap.notifications.active_toasts.is_empty();
        let Some(surface) = self.component_surface(NOTIFICATION_TOAST_SURFACE_ID) else {
            if !should_show {
                *self
                    .notification_toast_monitor
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                self.notification_keyboard_mode
                    .store(false, Ordering::Release);
                self.notification_expanded.store(false, Ordering::Release);
            } else {
                let mut pinned = self
                    .notification_toast_monitor
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if pinned.is_none() {
                    *pinned = Some(self.resolve_target_monitor(snap, None, None, None));
                }
            }
            return;
        };

        let currently_visible = surface.visible.load(Ordering::Acquire);
        if should_show && !currently_visible {
            let resolved = self.resolve_target_monitor(snap, None, None, None);
            *self
                .notification_toast_monitor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(resolved.clone());
            self.update_notification_toast_target(&resolved);
            surface.visible.store(true, Ordering::Release);
            self.sync_all_surfaces(snap);
            surface.handle.show();
        } else if !should_show && currently_visible {
            *self
                .notification_toast_monitor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.notification_expanded.store(false, Ordering::Release);
            if self
                .notification_keyboard_mode
                .swap(false, Ordering::AcqRel)
            {
                surface.handle.release_keys();
            }
            surface.visible.store(false, Ordering::Release);
            surface.handle.update(|host, _| {
                host.component.on_hide();
            });
            surface.handle.hide();
            self.sync_all_surfaces(snap);
        } else if !should_show {
            *self
                .notification_toast_monitor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.notification_expanded.store(false, Ordering::Release);
            self.notification_keyboard_mode
                .store(false, Ordering::Release);
        }
    }

    /// Returns whether notification toast keyboard navigation mode is currently active.
    #[must_use]
    pub fn is_notification_keyboard_mode(&self) -> bool {
        self.notification_keyboard_mode.load(Ordering::Acquire)
    }

    /// Returns the name of the Hyprland monitor currently pinned for active notification toasts.
    #[must_use]
    pub fn pinned_notification_monitor(&self) -> Option<String> {
        self.notification_toast_monitor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|m| m.name.clone())
    }

    /// Enables or disables interactive keyboard navigation mode (`KeyPolicy::Exclusive` vs
    /// `KeyPolicy::None`) on the native toast stack.
    pub fn set_notification_keyboard_mode(&self, enabled: bool) -> bool {
        if enabled {
            let snap = self.hub.snapshot();
            if snap.notifications.active_toasts.is_empty() {
                self.notification_keyboard_mode
                    .store(false, Ordering::Release);
                return false;
            }
            self.sync_notification_toast_surface(&snap);
            self.notification_keyboard_mode
                .store(true, Ordering::Release);
            if let Some(surface) = self.component_surface(NOTIFICATION_TOAST_SURFACE_ID) {
                surface.handle.update(|host, _| {
                    let _ = host.component.on_ipc("keyboard-on", &[], &host.dispatcher);
                });
                surface.handle.request_keys();
            }
            true
        } else {
            let was_on = self
                .notification_keyboard_mode
                .swap(false, Ordering::AcqRel);
            if let Some(surface) = self.component_surface(NOTIFICATION_TOAST_SURFACE_ID) {
                surface.handle.update(|host, _| {
                    let _ = host.component.on_ipc("keyboard-off", &[], &host.dispatcher);
                });
                if was_on {
                    surface.handle.release_keys();
                }
            }
            false
        }
    }

    /// Toggles interactive keyboard navigation mode on the active toast stack.
    /// Returns `None` when 0 active toasts exist.
    pub fn toggle_notification_keyboard_mode(&self) -> Option<bool> {
        if self.hub.snapshot().notifications.active_toasts.is_empty() {
            let _ = self.set_notification_keyboard_mode(false);
            return None;
        }
        let next = !self.notification_keyboard_mode.load(Ordering::Acquire);
        Some(self.set_notification_keyboard_mode(next))
    }

    /// Toggles expanded body/deck view on the active notification toast stack.
    pub fn toggle_notification_expand(&self) -> bool {
        if self.hub.snapshot().notifications.active_toasts.is_empty() {
            self.notification_expanded.store(false, Ordering::Release);
            return false;
        }
        let next = !self.notification_expanded.load(Ordering::Acquire);
        self.notification_expanded.store(next, Ordering::Release);
        if let Some(surface) = self.component_surface(NOTIFICATION_TOAST_SURFACE_ID) {
            let cmd = if next { "expand-on" } else { "expand-off" };
            surface.handle.update(move |host, _| {
                let _ = host.component.on_ipc(cmd, &[], &host.dispatcher);
            });
        }
        next
    }

    /// Opens or toggles the native `runeshell.notifications` Notification Center panel,
    /// marking unread notifications as read when opened.
    pub fn toggle_notification_center(&self) -> bool {
        let open = self.toggle_luau_popout(NOTIFICATION_CENTER_EXTENSION_ID, None, false, None);
        if open {
            self.hub.notifications().mark_all_read();
        }
        open
    }

    /// Invokes a notification by `id` (or newest active when `None`) and executes its
    /// `omarchy-exec-argv` or Hyprland sender window focus.
    fn invoke_notification_target(&self, id: Option<u32>) -> bool {
        let Some(target) = self.hub.notifications().invoke(id, None) else {
            return false;
        };
        if self.is_notification_keyboard_mode() {
            let _ = self.set_notification_keyboard_mode(false);
        }
        self.hub.execute_invoke_target(&target);
        true
    }

    /// Invokes a named action key or 0-based action index on notification `id` and executes its
    /// `omarchy-actions` argv or Hyprland sender window focus.
    fn invoke_notification_action_target(&self, id: u32, key_or_index: &str) -> bool {
        let Some(target) = self
            .hub
            .notifications()
            .invoke_action(id, key_or_index, None)
        else {
            return false;
        };
        if self.is_notification_keyboard_mode() {
            let _ = self.set_notification_keyboard_mode(false);
        }
        self.hub.execute_invoke_target(&target);
        true
    }

    fn update_luau_modal_target(&self, resolved: &ResolvedMonitor) {
        let Some(surface) = self.component_surface(LUAU_MODAL_SURFACE_ID) else {
            return;
        };
        *surface
            .monitor_global_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = resolved.global_id;
        *surface
            .monitor_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = resolved.name.clone();

        let target_display = display_target_for_output(resolved.global_id);
        let display_changed = {
            let mut last = surface
                .last_display
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *last != target_display {
                *last = target_display.clone();
                true
            } else {
                false
            }
        };
        if display_changed {
            surface.handle.set_display(target_display);
        }

        surface
            .handle
            .set_placement(Some(OverlayPlacement::FullScreen));

        let resized = {
            let mut last = surface
                .last_size
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if (last.0 - resolved.size.0).abs() > 0.5 || (last.1 - resolved.size.1).abs() > 0.5 {
                *last = resolved.size;
                true
            } else {
                false
            }
        };
        if resized {
            surface.handle.resize(resolved.size);
        }
    }

    /// Returns a cloned copy of the currently active standalone Luau modal, if any.
    #[must_use]
    pub fn active_modal(&self) -> Option<ActiveModal> {
        self.active_modal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the shared [`ActiveModalState`] handle coordinated with `LuauModalSurface`.
    #[must_use]
    pub fn active_modal_state(&self) -> ActiveModalState {
        Arc::clone(&self.active_modal)
    }

    /// Opens a standalone [`runeshell_luau::ExtensionKind::Modal`] extension by ID or command
    /// alias, enforcing strict mutual exclusion against the Start Menu, bar popouts/panels,
    /// `QuickPanel`, tooltips, and any previously open modal.
    ///
    /// Returns `Ok(true)` if the modal opened, `Ok(false)` if cancelled by `on_open`, or
    /// `Err(msg)` if no matching modal extension is loaded.
    pub fn open_modal(
        &self,
        modal_id_or_alias: &str,
        args: serde_json::Value,
        monitor: Option<&str>,
    ) -> Result<bool, String> {
        let ext_mgr = self
            .extensions
            .as_ref()
            .ok_or_else(|| "extension manager is not attached".to_owned())?;

        let (ext_id, spec) = {
            let mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let resolved = mgr
                .resolve_modal_id(modal_id_or_alias)
                .ok_or_else(|| format!("unknown modal extension `{modal_id_or_alias}`"))?;
            let spec = mgr
                .modal_spec(&resolved)
                .ok_or_else(|| format!("extension `{resolved}` is not a modal extension"))?;
            (resolved, spec)
        };

        let snap = self.hub.snapshot();
        let resolved = self.resolve_target_monitor(&snap, monitor, None, None);
        let scale = resolved
            .name
            .as_deref()
            .and_then(|name| {
                snap.hyprland
                    .monitors
                    .iter()
                    .find(|m| m.name == name)
                    .map(|m| m.scale)
            })
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0);
        let corner_radius = if snap.geometry.corner_radius.is_finite() {
            snap.geometry.corner_radius.max(0.0)
        } else {
            0.0
        };
        let open_generation = self
            .modal_open_gen
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let modal_ctx = ModalCtx {
            monitor_name: resolved
                .name
                .clone()
                .unwrap_or_else(|| "primary".to_owned()),
            monitor_width: resolved.size.0.round().max(1.0) as u32,
            monitor_height: resolved.size.1.round().max(1.0) as u32,
            scale: f64::from(scale),
            font_scale: snap.style.font_scale(),
            corner_radius,
            reduce_motion: !snap.geometry.animations_enabled,
            is_light: snap.theme.is_light,
            open_generation,
            args: args.clone(),
        };

        // Strict mutual exclusion before invoking `on_open`: dismiss Start Menu, Unified Settings,
        // bar popouts, QuickPanel, tooltips, and any previously open modal (`"replaced"`).
        self.hide_embedded_launcher_only();
        self.close_settings_window_if_open();
        self.dismiss_non_modal_popouts_and_panels();
        self.close_active_modal(None, "replaced");

        let outcome = {
            let mut mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.on_modal_open(&ext_id, args.clone(), &modal_ctx)
        };
        let Some(outcome) = outcome else {
            self.sync_all_surfaces(&snap);
            return Err(format!("modal `{ext_id}` failed to open"));
        };
        if outcome.cancel {
            if let Some(msg) = outcome.notify {
                tracing::info!(modal = %ext_id, notify = %msg, "modal open cancelled by extension");
            }
            self.sync_all_surfaces(&snap);
            return Ok(false);
        }

        let active = ActiveModal {
            ext_id,
            spec: spec.clone(),
            open_generation,
            args,
            monitor_name: resolved.name.clone(),
            monitor_global_id: resolved.global_id,
        };
        *self
            .active_modal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(active);

        self.update_luau_modal_target(&resolved);
        if let Some(surface) = self.component_surface(LUAU_MODAL_SURFACE_ID) {
            surface.visible.store(true, Ordering::Release);
            let animated = snap.geometry.animations_enabled;
            let mon_name = resolved.name.clone();
            let mon_gid = resolved.global_id;
            let mon_size = resolved.size;
            let snap_clone = snap.clone();
            surface.handle.update(move |host, tx| {
                host.ctx.snapshot = snap_clone;
                host.ctx.monitor_name = mon_name;
                host.ctx.monitor_global_id = mon_gid;
                host.ctx.monitor_size = mon_size;
                if animated {
                    tx.animated();
                }
            });
            surface.handle.show();
            if spec.keys != ModalKeyPolicy::None {
                surface.handle.request_keys();
            } else {
                surface.handle.release_keys();
            }
        }
        self.sync_all_surfaces(&snap);
        Ok(true)
    }

    /// Toggles a standalone modal extension by ID or command alias. Returns `Ok(true)` if opened,
    /// `Ok(false)` if closed (or cancelled).
    pub fn toggle_modal(
        &self,
        modal_id_or_alias: &str,
        args: serde_json::Value,
        monitor: Option<&str>,
    ) -> Result<bool, String> {
        let ext_mgr = self
            .extensions
            .as_ref()
            .ok_or_else(|| "extension manager is not attached".to_owned())?;
        let canonical_id = {
            let mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.resolve_modal_id(modal_id_or_alias)
                .ok_or_else(|| format!("unknown modal extension `{modal_id_or_alias}`"))?
        };
        let is_same_open = self
            .active_modal()
            .is_some_and(|active| active.ext_id == canonical_id);
        if is_same_open {
            self.close_active_modal(Some(&canonical_id), "ipc");
            Ok(false)
        } else {
            self.open_modal(&canonical_id, args, monitor)
        }
    }

    fn close_settings_window_if_open(&self) {
        let handle = self
            .settings_window
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(win) = handle
            && win.is_ready()
        {
            win.close();
        }
    }

    /// Closes the currently active standalone modal (optionally filtered to `expected_modal_id` or
    /// its command alias), invoking `on_close(state, reason)` once and hiding `"luau-modal"`.
    pub fn close_active_modal(&self, expected_modal_id: Option<&str>, reason: &str) -> bool {
        let trimmed_expected = expected_modal_id.map(str::trim).filter(|s| !s.is_empty());
        let resolved_expected = trimmed_expected.and_then(|trimmed| {
            self.extensions
                .as_ref()
                .and_then(|ext_mgr| {
                    ext_mgr
                        .try_lock()
                        .ok()
                        .and_then(|m| m.resolve_modal_id(trimmed))
                })
                .or_else(|| Some(trimmed.to_owned()))
        });

        let taken = {
            let mut guard = self
                .active_modal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match (&*guard, resolved_expected.as_deref()) {
                (Some(active), Some(expected))
                    if active.ext_id != expected
                        && !active.spec.commands.iter().any(|cmd| cmd == expected) =>
                {
                    return false;
                }
                (Some(_), _) => guard.take(),
                (None, _) => None,
            }
        };

        let had_active = taken.is_some();
        if let Some(active) = taken
            && let Some(ext_mgr) = &self.extensions
        {
            if let Ok(mut mgr) = ext_mgr.try_lock() {
                mgr.on_modal_close(&active.ext_id, reason);
            } else {
                let ext_mgr_owned = Arc::clone(ext_mgr);
                let ext_id_owned = active.ext_id;
                let reason_owned = reason.to_owned();
                self.hub.spawn_blocking(move || {
                    let mut mgr = ext_mgr_owned
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mgr.on_modal_close(&ext_id_owned, &reason_owned);
                });
            }
        }

        let snap = self.hub.snapshot();
        let mut hid_surface = false;
        if let Some(surface) = self.component_surface(LUAU_MODAL_SURFACE_ID)
            && surface.visible.swap(false, Ordering::AcqRel)
        {
            hid_surface = true;
            let animated = snap.geometry.animations_enabled;
            surface.handle.release_keys();
            surface.handle.update(move |host, tx| {
                host.component.on_hide();
                if animated {
                    tx.animated();
                }
            });
            surface.handle.hide();
        }
        if had_active || hid_surface {
            self.sync_all_surfaces(&snap);
            true
        } else {
            false
        }
    }

    /// Dispatches a [`ShellAction`] through this controller (used by `RealHostBridge`).
    pub fn dispatch_shell_action(self: &Arc<Self>, action: ShellAction) {
        self.execute_action(action);
    }

    /// Opens an anchored Luau `PopupCard` or `KeyboardPanel` owned by `owner_id`, closing the
    /// embedded Start Menu launcher and any active modal first for mutual exclusion.
    pub fn open_luau_popout(
        &self,
        owner_id: &str,
        panel_id: Option<&str>,
        is_card: bool,
        monitor: Option<&str>,
    ) {
        self.hide_embedded_launcher_only();
        self.close_active_modal(None, "replaced");
        if self.is_notification_keyboard_mode() {
            let _ = self.set_notification_keyboard_mode(false);
        }
        let now = Instant::now();
        if let Some(tt) = self.tooltip_manager() {
            let _ = tt.dismiss(now, false);
        }

        let snap = self.hub.snapshot();
        let resolved = self.resolve_target_monitor(&snap, monitor, None, Some(owner_id));
        let (bar_edge, bar_thickness, bar_clearance, floating, fx, fy, gaps_out) =
            self.effective_bar_geometry(&snap, resolved.name.as_deref());

        let layout_zone = find_bar_layout_entry(&snap.config.bar.layout, owner_id).map(|(z, _)| z);
        let captured_anchor = self
            .bar_anchors
            .get(resolved.name.as_deref(), resolved.global_id, owner_id)
            .or_else(|| {
                (layout_zone == Some(BarZone::Tray))
                    .then(|| {
                        self.bar_anchors.get(
                            resolved.name.as_deref(),
                            resolved.global_id,
                            "omarchy.tray",
                        )
                    })
                    .flatten()
            });

        let section = layout_zone
            .map(bar_zone_to_section)
            .or_else(|| captured_anchor.as_ref().map(|a| a.section))
            .unwrap_or(if is_card {
                BarSection::Right
            } else {
                BarSection::Center
            });

        let card_size = preferred_luau_panel_size(owner_id, panel_id, is_card);

        let mut popups = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.sync_bar_anchors_to_popups(&mut popups, &resolved);

        let anchor_rect = captured_anchor
            .as_ref()
            .map(|a| a.rect)
            .or_else(|| {
                popups
                    .find_bar_target(owner_id, resolved.global_id)
                    .map(|t| t.rect)
            })
            .unwrap_or_else(|| {
                fallback_anchor_for_section(
                    section,
                    bar_edge,
                    bar_thickness,
                    floating.then_some((fx, fy)),
                    gaps_out,
                    resolved.size,
                )
            });

        let kind = if is_card {
            PopoutKind::Card(PopupCardSpec {
                owner_id: owner_id.to_owned(),
                namespace: format!("runeshell-popup-{owner_id}"),
                section,
                anchor_rect,
                size: card_size,
                max_height: Some(card_size.1),
                bar_edge,
                bar_thickness: bar_clearance,
                gaps_out,
                monitor_size: resolved.size,
                monitor_global_id: resolved.global_id,
                fit_height: true,
                outside_click_dismiss: true,
            })
        } else {
            PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                owner_id: owner_id.to_owned(),
                namespace: format!("runeshell-panel-{owner_id}"),
                section,
                anchor_rect,
                card_size,
                bar_edge,
                bar_thickness: bar_clearance,
                gaps_out,
                monitor_size: resolved.size,
                monitor_global_id: resolved.global_id,
                focus_prime_duration: FOCUS_PRIME_DURATION,
            })
        };

        popups.request_popout(kind, false, now);
        drop(popups);

        self.update_luau_panel_target(&resolved);
        if self.has_component_surface(LUAU_PANEL_SURFACE_ID) {
            let _ = self.set_surface_visible(LUAU_PANEL_SURFACE_ID, true);
        } else {
            self.sync_all_surfaces(&snap);
        }
    }

    /// Toggles an anchored Luau `PopupCard` or `KeyboardPanel` owned by `owner_id`. Returns `true`
    /// if the popout is now open, or `false` if it was closed.
    pub fn toggle_luau_popout(
        &self,
        owner_id: &str,
        panel_id: Option<&str>,
        is_card: bool,
        monitor: Option<&str>,
    ) -> bool {
        if self.active_popout_owner().as_deref() == Some(owner_id) {
            self.close_luau_popout(Some(owner_id));
            false
        } else {
            self.open_luau_popout(owner_id, panel_id, is_card, monitor);
            true
        }
    }

    /// Closes the active Luau popout (optionally only when owned by `expected_owner`) and hides
    /// `"luau-panel"` if mounted.
    pub fn close_luau_popout(&self, expected_owner: Option<&str>) {
        let dismissed = {
            let mut popups = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match expected_owner {
                Some(owner) => popups.dismiss_if_owner(owner),
                None => popups.dismiss().is_some(),
            }
        };
        if !dismissed && expected_owner.is_some() {
            return;
        }
        if self.has_component_surface(LUAU_PANEL_SURFACE_ID) {
            let _ = self.set_surface_visible(LUAU_PANEL_SURFACE_ID, false);
        } else {
            let snap = self.hub.snapshot();
            self.sync_all_surfaces(&snap);
        }
    }

    fn active_bar_exclusive_zone(&self, bar_thickness: f32, floating: bool) -> f32 {
        if !self.is_bar_hidden() && !floating && bar_thickness.is_finite() && bar_thickness > 0.0 {
            bar_thickness.ceil()
        } else {
            0.0
        }
    }

    /// Requests a floating bar tooltip on behalf of a `.luau` extension.
    pub fn show_extension_tooltip(&self, owner_id: &str, text: String) {
        let Some(tt) = self.tooltip_manager() else {
            return;
        };
        let snap = self.hub.snapshot();
        let resolved = self.resolve_target_monitor(&snap, None, None, Some(owner_id));
        let (bar_edge, bar_thickness, _bar_clearance, floating, fx, fy, gaps_out) =
            self.effective_bar_geometry(&snap, resolved.name.as_deref());
        let floating_margins = floating.then_some((fx, fy));
        let section = find_bar_layout_entry(&snap.config.bar.layout, owner_id)
            .map(|(z, _)| bar_zone_to_section(z))
            .unwrap_or(BarSection::Center);
        let anchor_rect = self
            .bar_anchors
            .get(resolved.name.as_deref(), resolved.global_id, owner_id)
            .map(|a| {
                align_tooltip_anchor_to_bar(
                    a.rect,
                    bar_edge,
                    bar_thickness,
                    floating_margins,
                    resolved.size,
                )
            })
            .unwrap_or_else(|| {
                fallback_anchor_for_section(
                    section,
                    bar_edge,
                    bar_thickness,
                    floating_margins,
                    gaps_out,
                    resolved.size,
                )
            });
        let _ = tt.hover_enter(
            TooltipRequest {
                owner_id: owner_id.to_owned(),
                text,
                anchor_rect,
                bar_edge,
                bar_exclusive_zone: self.active_bar_exclusive_zone(bar_thickness, floating),
                is_panel: false,
                monitor_size: resolved.size,
                monitor_global_id: resolved.global_id,
            },
            Instant::now(),
        );
    }

    /// Dismisses a floating bar tooltip requested by a `.luau` extension.
    pub fn hide_extension_tooltip(&self, owner_id: Option<&str>) {
        let Some(tt) = self.tooltip_manager() else {
            return;
        };
        let now = Instant::now();
        if let Some(owner) = owner_id {
            let _ = tt.hover_leave(owner, now);
        } else {
            let _ = tt.dismiss(now, false);
        }
    }

    /// Dispatches an IPC action to `target` (`shell`, `launcher`, `omarchy.bar`, `settings`,
    /// mounted Rust surfaces, or `.luau` extension IPC targets).
    pub fn dispatch_target(
        self: &Arc<Self>,
        target: &str,
        action: &str,
        args: &[String],
    ) -> Response {
        self.dispatch_target_action(target, action, args)
    }

    /// Pushes the latest [`ShellSnapshot`] into all mounted component surfaces and updates native
    /// Wayland layer/exclusive-zone properties.
    pub fn sync_all_surfaces(&self, snapshot: &ShellSnapshot) {
        let prefs = self
            .prefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let visible_surfaces = self.visible_set();
        let bar_hidden = self.bar_hidden.load(Ordering::Acquire);
        let drag_active = self.bar_drag_active.load(Ordering::Acquire);
        let (passthrough_enabled, floating_margins) = {
            let rt = self
                .runtime_settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                rt.fullscreen_passthrough,
                (rt.floating_margin_x, rt.floating_margin_y),
            )
        };
        let active_popout_owner = self.effective_active_popout_owner();
        let bar_bleed = snapshot.theme.effects.for_bar().max_bleed_px();
        let mounted = self.component_surfaces();

        for surface in mounted {
            let next_snap = snapshot.clone();
            let next_prefs = prefs.clone();
            let next_visible = visible_surfaces.clone();
            let next_popout = active_popout_owner.clone();
            let is_visible = surface.visible.load(Ordering::Acquire);

            let pinned_gid = *surface
                .monitor_global_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stored_name = surface
                .monitor_name
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let requested_name = if pinned_gid.is_some()
                || ((surface.id == LUAU_PANEL_SURFACE_ID
                    || surface.id == LUAU_MODAL_SURFACE_ID
                    || surface.id == NOTIFICATION_TOAST_SURFACE_ID)
                    && is_visible)
            {
                stored_name.as_deref()
            } else {
                None
            };
            let resolved = self.resolve_target_monitor(snapshot, requested_name, pinned_gid, None);
            let monitor_name = resolved.name.or(stored_name);
            let monitor_size = resolved.size;
            let mon_gid = pinned_gid.or(resolved.global_id);

            if let Some(name) = &monitor_name {
                *surface
                    .monitor_name
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(name.clone());
            }

            let under_fullscreen = monitor_name
                .as_deref()
                .is_some_and(|name| self.is_monitor_fullscreen(name));

            let adjusted = self.adjusted_placement_for_snapshot(
                surface.spec.placement,
                snapshot,
                monitor_name.as_deref(),
                surface.uses_dynamic_bar_thickness,
            );

            let desired_layer = surface.spec.wayland_layer();
            let layer_changed = {
                let mut last_layer = surface
                    .last_wayland_layer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *last_layer != desired_layer {
                    *last_layer = desired_layer;
                    true
                } else {
                    false
                }
            };
            if layer_changed {
                surface.handle.set_wayland_layer(desired_layer);
            }

            let desired_zone = surface
                .spec
                .wayland_exclusive_zone_for(&adjusted, &prefs, is_visible, bar_hidden);
            let zone_changed = {
                let mut last_zone = surface
                    .last_exclusive_zone
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *last_zone != desired_zone {
                    *last_zone = desired_zone;
                    true
                } else {
                    false
                }
            };
            if zone_changed {
                surface.handle.set_exclusive_zone(desired_zone);
            }

            let desired_span = adjusted.span_edge();
            let span_changed = {
                let mut last_span = surface
                    .last_span_edge
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *last_span != desired_span {
                    *last_span = desired_span;
                    true
                } else {
                    false
                }
            };
            if span_changed {
                surface.handle.set_span_edge(desired_span);
            }

            if !is_visible && !adjusted.is_bar() {
                continue;
            }

            if adjusted.is_bar() {
                let (size, placement) =
                    adjusted.resolve_with_bleed(monitor_size, &prefs, bar_bleed);
                let resized = {
                    let mut last = surface
                        .last_size
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if (last.0 - size.0).abs() > 0.5 || (last.1 - size.1).abs() > 0.5 {
                        *last = size;
                        true
                    } else {
                        false
                    }
                };
                let placement_changed = {
                    let mut last_placement = surface
                        .last_placement
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *last_placement != Some(placement) {
                        *last_placement = Some(placement);
                        true
                    } else {
                        false
                    }
                };
                if placement_changed {
                    surface.handle.set_placement(Some(placement));
                }
                if resized {
                    surface.handle.resize(size);
                }

                let desired_input = effective_bar_input_with_bleed(
                    surface.spec.input,
                    under_fullscreen && passthrough_enabled,
                    drag_active,
                    bar_bleed,
                );
                let input_changed = {
                    let mut last_input = surface
                        .last_input
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *last_input != desired_input {
                        *last_input = desired_input;
                        true
                    } else {
                        false
                    }
                };
                if input_changed {
                    surface.handle.set_input(desired_input);
                }
            } else if matches!(adjusted, SurfacePlacement::FullScreen) {
                let resized = {
                    let mut last = surface
                        .last_size
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if (last.0 - monitor_size.0).abs() > 0.5
                        || (last.1 - monitor_size.1).abs() > 0.5
                    {
                        *last = monitor_size;
                        true
                    } else {
                        false
                    }
                };
                if resized {
                    surface.handle.resize(monitor_size);
                }
            }

            surface.handle.update(move |host, tx| {
                let prev_anim = host.component.needs_animation(&host.ctx);
                host.ctx.snapshot = next_snap;
                host.ctx.prefs = next_prefs;
                host.ctx.visible_surfaces = next_visible;
                host.ctx.monitor_name = monitor_name;
                host.ctx.monitor_global_id = mon_gid;
                host.ctx.monitor_size = monitor_size;
                host.ctx.floating_margins = floating_margins;
                host.ctx.bar_hidden = bar_hidden;
                host.ctx.under_fullscreen = under_fullscreen;
                host.ctx.active_popout_owner = next_popout;
                let next_anim = host.component.needs_animation(&host.ctx);
                if next_anim && !prev_anim {
                    tx.wake_after(Duration::from_millis(16));
                }
            });
        }
    }

    pub fn set_surface_visible(&self, id: &str, show: bool) -> Result<bool, String> {
        let kind = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or_else(|| format!("unknown surface `{id}`"))?;

        match kind {
            MountedSurfaceKind::Launcher(launcher) => {
                let changed = if show {
                    let was_vis = launcher.is_visible();
                    self.dismiss_popouts_and_panels();
                    launcher.show_route("root");
                    !was_vis
                } else {
                    launcher.hide()
                };
                let snap = self.hub.snapshot();
                self.sync_all_surfaces(&snap);
                Ok(changed)
            }
            MountedSurfaceKind::Component(surface) => {
                // Mutual exclusion: opening any interactive non-bar surface (e.g. `quick-panel`,
                // `luau-panel`) closes the embedded Start Menu launcher first (`release_keys();
                // hide()`), while passive HUD overlays (`luau-hud`, e.g. `key-visualizer`) never
                // dismiss an open Start Menu.
                if show
                    && !surface.spec.placement.is_bar()
                    && surface.id != LUAU_HUD_SURFACE_ID
                    && surface.id != NOTIFICATION_TOAST_SURFACE_ID
                {
                    self.hide_embedded_launcher_only();
                    if surface.id != LUAU_MODAL_SURFACE_ID {
                        self.close_active_modal(None, "replaced");
                    }
                }

                let prev = surface.visible.swap(show, Ordering::AcqRel);
                let snap = self.hub.snapshot();
                if show {
                    self.sync_all_surfaces(&snap);
                    surface.handle.show();
                    if surface.spec.keys.takes_keys() {
                        surface.handle.request_keys();
                    }
                } else {
                    let release_toast_keys = surface.id == NOTIFICATION_TOAST_SURFACE_ID
                        && self
                            .notification_keyboard_mode
                            .swap(false, Ordering::AcqRel);
                    if surface.spec.keys.takes_keys() || release_toast_keys {
                        surface.handle.release_keys();
                    }
                    surface.handle.hide();
                    self.sync_all_surfaces(&snap);
                }
                Ok(prev != show)
            }
        }
    }

    pub fn toggle_surface(&self, id: &str) -> Result<bool, String> {
        let currently_visible = {
            let guard = self
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let surface = guard
                .get(id)
                .ok_or_else(|| format!("unknown surface `{id}`"))?;
            surface.is_visible()
        };
        let next = !currently_visible;
        let _ = self.set_surface_visible(id, next)?;
        Ok(next)
    }

    fn execute_action(self: &Arc<Self>, action: ShellAction) {
        match action {
            ShellAction::SwitchWorkspace(id) => {
                if let Err(err) = self.hub.switch_workspace(id) {
                    tracing::warn!(workspace = id, error = %err, "failed to switch workspace");
                }
            }
            ShellAction::ShowSurface(id) => {
                if let Err(err) = self.set_surface_visible(&id, true) {
                    tracing::warn!(surface = %id, error = %err, "failed to show surface");
                }
            }
            ShellAction::HideSurface(id) => {
                if let Err(err) = self.set_surface_visible(&id, false) {
                    tracing::warn!(surface = %id, error = %err, "failed to hide surface");
                }
            }
            ShellAction::ToggleSurface(id) => {
                if let Err(err) = self.toggle_surface(&id) {
                    tracing::warn!(surface = %id, error = %err, "failed to toggle surface");
                }
            }
            ShellAction::CycleTheme => {
                let next = self.hub.cycle_theme();
                tracing::info!(?next, "cycled shell theme");
            }
            ShellAction::SetThemeSource(source) => {
                self.hub.set_theme_source(source);
            }
            ShellAction::ReloadTheme => {
                self.hub.reload_theme();
                self.hub.refresh_hyprland();
                self.hub.refresh_geometry();
                if let Some(launcher) = self.launcher_handle() {
                    launcher.refresh();
                    let snap = self.hub.snapshot();
                    self.sync_launcher_from_snapshot(&snap);
                } else {
                    self.hub.notify_launcher_refresh();
                }
            }
            ShellAction::ReloadHyprland => {
                if let Err(err) = self.hub.reload_hyprland() {
                    tracing::warn!(error = %err, "failed to reload Hyprland");
                }
            }
            ShellAction::ToggleBarFloating => {
                {
                    let mut prefs = self
                        .prefs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    prefs.floating_bar = !prefs.floating_bar;
                }
                let snap = self.hub.snapshot();
                self.sync_all_surfaces(&snap);
            }
            ShellAction::ToggleBarHidden => {
                let _ = self.toggle_bar_hidden();
            }
            ShellAction::SetBarHidden(hidden) => {
                self.set_bar_hidden(hidden, true);
            }
            ShellAction::SyncBarHidden => {
                let _ = self.sync_bar_hidden_from_disk();
            }
            ShellAction::ToggleLauncher { route } => {
                if self.toggle_launcher_route(&route).is_none() {
                    // Fallback when embedded launcher is explicitly disabled.
                    self.dismiss_popouts_and_panels();
                    let snap = self.hub.snapshot();
                    self.sync_all_surfaces(&snap);
                    if let Err(err) = self.hub.toggle_launcher(&route) {
                        tracing::warn!(route = %route, error = %err, "failed to toggle startmenu launcher");
                    }
                }
            }
            ShellAction::OpenLauncherSettings => {
                self.open_unified_settings(None);
            }
            ShellAction::OpenSettings { page } => {
                self.open_unified_settings(page.as_deref());
            }
            ShellAction::OpenModal {
                modal_id,
                args,
                monitor,
            } => {
                if let Err(err) = self.open_modal(&modal_id, args, monitor.as_deref()) {
                    tracing::warn!(modal = %modal_id, error = %err, "failed to open modal");
                }
            }
            ShellAction::ToggleModal {
                modal_id,
                args,
                monitor,
            } => {
                if let Err(err) = self.toggle_modal(&modal_id, args, monitor.as_deref()) {
                    tracing::warn!(modal = %modal_id, error = %err, "failed to toggle modal");
                }
            }
            ShellAction::CloseModal { modal_id, reason } => {
                self.close_active_modal(modal_id.as_deref(), reason.as_deref().unwrap_or("ipc"));
            }
            ShellAction::ToggleDnd => {
                let _ = self.hub.toggle_dnd();
            }
            ShellAction::DismissNotification { all } => {
                let _ = self.hub.dismiss_notification(all);
            }
            ShellAction::InvokeNotification => {
                let _ = self.invoke_notification_target(None);
            }
            ShellAction::TogglePanel(panel_id) => {
                let _ = self.set_surface_visible("quick-panel", false);
                let canonical = resolve_canonical_extension_id(&panel_id);
                let open = self.toggle_luau_popout(canonical.as_ref(), None, false, None);
                if open && canonical.as_ref() == NOTIFICATION_CENTER_EXTENSION_ID {
                    self.hub.notifications().mark_all_read();
                }
            }
            ShellAction::SetNotificationKeyboardMode(enabled) => {
                let _ = self.set_notification_keyboard_mode(enabled);
            }
            ShellAction::SetNotificationAppMuted { app_name, muted } => {
                if let Err(err) = self.hub.set_notification_app_muted(&app_name, muted) {
                    tracing::warn!(
                        app = %app_name,
                        error = %err,
                        "failed to persist muted notification app to shell.json"
                    );
                }
            }
            ShellAction::FocusNotificationWindow {
                sender_pid,
                desktop_entry,
                app_name,
            } => {
                self.hub
                    .focus_notification_window(sender_pid, desktop_entry, app_name);
            }
            ShellAction::SendTestNotification => {
                let _ = self.hub.send_test_notification();
            }
            ShellAction::SpawnCommand(cmd) => {
                if let Err(err) = self.hub.spawn_command(&cmd) {
                    tracing::warn!(command = %cmd, error = %err, "failed to spawn command");
                }
            }
            ShellAction::RequestPopout {
                owner_id,
                anchor_rect,
                monitor_global_id,
            } => {
                // Mutual exclusion: opening any bar popout/panel closes the embedded launcher and
                // any active standalone modal first.
                self.hide_embedded_launcher_only();
                self.close_active_modal(None, "replaced");
                if self.is_notification_keyboard_mode() {
                    let _ = self.set_notification_keyboard_mode(false);
                }
                let now = Instant::now();
                if let Some(tt) = self.tooltip_manager() {
                    let _ = tt.dismiss(now, false);
                }
                let snap = self.hub.snapshot();
                let resolved =
                    self.resolve_target_monitor(&snap, None, monitor_global_id, Some(&owner_id));
                let (bar_edge, _, bar_clearance, _, _, _, gaps_out) =
                    self.effective_bar_geometry(&snap, resolved.name.as_deref());
                let section = find_bar_layout_entry(&snap.config.bar.layout, &owner_id)
                    .map(|(z, _)| bar_zone_to_section(z));
                let mut popups = self
                    .popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                self.sync_bar_anchors_to_popups(&mut popups, &resolved);
                let resolved_section = section
                    .or_else(|| {
                        popups
                            .find_bar_target(&owner_id, resolved.global_id)
                            .map(|t| t.section)
                    })
                    .unwrap_or(BarSection::Right);
                let requested_anchor = LogicalRect::from_array(anchor_rect);
                let already_cycled_panel = matches!(
                    popups.active(),
                    Some(active)
                        if matches!(
                            &active.kind,
                            PopoutKind::KeyboardPanel(existing) if existing.owner_id == owner_id
                        )
                );

                if already_cycled_panel {
                    // `LuauPanelSurface` already switched `PopupCoordinator` to the next
                    // same-section `KeyboardPanel` on `Tab` / `Shift+Tab`; refine its preferred
                    // size and monitor geometry without toggling it off or downgrading to `Card`.
                    let panel_size = preferred_luau_panel_size(&owner_id, None, false);
                    let panel_spec = KeyboardPanelSpec {
                        namespace: format!("runeshell-panel-{owner_id}"),
                        owner_id,
                        section: resolved_section,
                        anchor_rect: requested_anchor,
                        card_size: panel_size,
                        bar_edge,
                        bar_thickness: bar_clearance,
                        gaps_out,
                        monitor_size: resolved.size,
                        monitor_global_id: resolved.global_id,
                        focus_prime_duration: FOCUS_PRIME_DURATION,
                    };
                    popups.request_popout(PopoutKind::KeyboardPanel(panel_spec), false, now);
                } else {
                    let card_size = preferred_luau_panel_size(&owner_id, None, true);
                    let spec = PopupCardSpec {
                        namespace: format!("runeshell-popup-{owner_id}"),
                        owner_id,
                        section: resolved_section,
                        anchor_rect: requested_anchor,
                        size: card_size,
                        max_height: Some(card_size.1),
                        bar_edge,
                        bar_thickness: bar_clearance,
                        gaps_out,
                        monitor_size: resolved.size,
                        monitor_global_id: resolved.global_id,
                        fit_height: true,
                        outside_click_dismiss: true,
                    };
                    popups.request_popout(PopoutKind::Card(spec), true, now);
                }
                let is_open = popups.active().is_some();
                drop(popups);

                if is_open {
                    self.update_luau_panel_target(&resolved);
                }
                if self.has_component_surface(LUAU_PANEL_SURFACE_ID) {
                    let _ = self.set_surface_visible(LUAU_PANEL_SURFACE_ID, is_open);
                } else {
                    self.sync_all_surfaces(&snap);
                }
            }
            ShellAction::DismissPopout => {
                self.popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .dismiss();
                if self.has_component_surface(LUAU_PANEL_SURFACE_ID) {
                    let _ = self.set_surface_visible(LUAU_PANEL_SURFACE_ID, false);
                } else {
                    let snap = self.hub.snapshot();
                    self.sync_all_surfaces(&snap);
                }
            }
            ShellAction::ShowTooltip {
                owner_id,
                text,
                anchor_rect,
                monitor_global_id,
            } => {
                if let Some(tt) = self.tooltip_manager() {
                    let snap = self.hub.snapshot();
                    let lookup_owner = owner_id.split(':').next().unwrap_or(&owner_id);
                    let resolved = self.resolve_target_monitor(
                        &snap,
                        None,
                        monitor_global_id,
                        Some(lookup_owner),
                    );
                    let (bar_edge, bar_thickness, _bar_clearance, floating, fx, fy, gaps_out) =
                        self.effective_bar_geometry(&snap, resolved.name.as_deref());
                    let floating_margins = floating.then_some((fx, fy));
                    let bar_local = LogicalRect::from_array(anchor_rect);
                    let bar_bleed = snap.theme.effects.for_bar().max_bleed_px();
                    let resolved_anchor = if bar_local.width > 0.0 && bar_local.height > 0.0 {
                        let translated = translate_bar_rect_to_monitor_with_bleed(
                            bar_local,
                            bar_edge,
                            bar_thickness,
                            floating_margins,
                            resolved.size,
                            bar_bleed,
                        );
                        align_tooltip_anchor_to_bar(
                            translated,
                            bar_edge,
                            bar_thickness,
                            floating_margins,
                            resolved.size,
                        )
                    } else {
                        let section = find_bar_layout_entry(&snap.config.bar.layout, lookup_owner)
                            .map(|(z, _)| bar_zone_to_section(z))
                            .unwrap_or(BarSection::Center);
                        self.bar_anchors
                            .get(resolved.name.as_deref(), resolved.global_id, lookup_owner)
                            .map(|a| {
                                align_tooltip_anchor_to_bar(
                                    a.rect,
                                    bar_edge,
                                    bar_thickness,
                                    floating_margins,
                                    resolved.size,
                                )
                            })
                            .unwrap_or_else(|| {
                                fallback_anchor_for_section(
                                    section,
                                    bar_edge,
                                    bar_thickness,
                                    floating_margins,
                                    gaps_out,
                                    resolved.size,
                                )
                            })
                    };
                    let _ = tt.hover_enter(
                        TooltipRequest {
                            owner_id,
                            text,
                            anchor_rect: resolved_anchor,
                            bar_edge,
                            bar_exclusive_zone: self
                                .active_bar_exclusive_zone(bar_thickness, floating),
                            is_panel: false,
                            monitor_size: resolved.size,
                            monitor_global_id: monitor_global_id.or(resolved.global_id),
                        },
                        Instant::now(),
                    );
                }
            }
            ShellAction::ShowPanelTooltip {
                owner_id,
                text,
                anchor_rect,
                monitor_global_id,
            } => {
                if let Some(tt) = self.tooltip_manager() {
                    let snap = self.hub.snapshot();
                    let lookup_owner = owner_id.split(':').next().unwrap_or(&owner_id);
                    let resolved = self.resolve_target_monitor(
                        &snap,
                        None,
                        monitor_global_id,
                        Some(lookup_owner),
                    );
                    let (bar_edge, bar_thickness, _, floating, _, _, _) =
                        self.effective_bar_geometry(&snap, resolved.name.as_deref());
                    let panel_anchor = LogicalRect::from_array(anchor_rect);
                    let resolved_anchor = if panel_anchor.width > 0.0 && panel_anchor.height > 0.0 {
                        panel_anchor
                    } else if let Some(card) = self
                        .popups
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .active_rect()
                    {
                        card
                    } else {
                        return;
                    };
                    let _ = tt.hover_enter(
                        TooltipRequest {
                            owner_id,
                            text,
                            anchor_rect: resolved_anchor,
                            bar_edge,
                            bar_exclusive_zone: self
                                .active_bar_exclusive_zone(bar_thickness, floating),
                            is_panel: true,
                            monitor_size: resolved.size,
                            monitor_global_id: monitor_global_id.or(resolved.global_id),
                        },
                        Instant::now(),
                    );
                }
            }
            ShellAction::HideTooltip { owner_id } => {
                if let Some(tt) = self.tooltip_manager() {
                    let now = Instant::now();
                    if let Some(owner) = owner_id {
                        let _ = tt.hover_leave(&owner, now);
                    } else {
                        let _ = tt.dismiss(now, false);
                    }
                }
            }
            ShellAction::Quit => {
                if let Some(mut guard) = self
                    .hot_reload
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    guard.stop();
                }
                if let Some(guard) = self
                    .service_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    guard.stop();
                }
                if let Some(bridge) = &self.luau_bridge {
                    bridge.shutdown();
                }
                if let Ok(mut guard) = self.settings_window.lock()
                    && let Some(win) = guard.take()
                {
                    win.close();
                }
                let tt = self
                    .tooltips
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(tt) = tt {
                    tt.close();
                }
                self.shutdown_session_services();
                self.hub.quit_isolated_launcher();
                self.hub.stop();
                let mounted: Vec<MountedSurfaceKind> = self
                    .surfaces
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .values()
                    .cloned()
                    .collect();
                for kind in mounted {
                    match kind {
                        MountedSurfaceKind::Component(surface) => {
                            surface.visible.store(false, Ordering::Release);
                            surface.handle.close();
                        }
                        MountedSurfaceKind::Launcher(launcher) => {
                            launcher.close();
                        }
                    }
                }
                self.app.quit();
            }
        }
    }

    fn dispatch_ipc(self: &Arc<Self>, request: Request) -> Response {
        match request {
            Request::Ping => Response::ok("pong"),
            Request::List => {
                let summaries = self.summaries();
                match serde_json::to_value(&summaries) {
                    Ok(data) => Response::ok_data(format!("{} surfaces", summaries.len()), data),
                    Err(err) => Response::err(err.to_string()),
                }
            }
            Request::Status => {
                let snap = self.hub.snapshot();
                let prefs = self
                    .prefs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let outputs: Vec<OutputInfo> = self.outputs().into_values().collect();
                let data = serde_json::json!({
                    "revision": snap.revision,
                    "theme": {
                        "id": snap.theme.id,
                        "name": snap.theme.name,
                        "from_omarchy": snap.theme.from_omarchy,
                        "is_light": snap.theme.is_light,
                    },
                    "clock": {
                        "time": snap.clock.time_seconds,
                        "date": snap.clock.date_short,
                    },
                    "prefs": prefs,
                    "bar_hidden": self.is_bar_hidden(),
                    "active_popout_owner": self.active_popout_owner(),
                    "outputs": outputs,
                    "hyprland": snap.hyprland,
                    "launcher": snap.launcher,
                    "notifications": {
                        "owned_dbus": snap.notifications.dbus_owned,
                        "owner_name": snap.notifications.owner_name,
                        "dnd": snap.notifications.dnd,
                        "active_count": snap.notifications.active_toasts.len(),
                        "history_count": snap.notifications.history.len(),
                        "unread_count": snap.notifications.unread_count,
                    },
                    "surfaces": self.summaries(),
                });
                Response::ok_data("ok", data)
            }
            Request::Show { id } => match self.set_surface_visible(&id, true) {
                Ok(_) => Response::ok(format!("shown {id}")),
                Err(err) => Response::err(err),
            },
            Request::Hide { id } => match self.set_surface_visible(&id, false) {
                Ok(_) => Response::ok(format!("hidden {id}")),
                Err(err) => Response::err(err),
            },
            Request::Toggle { id } => match self.toggle_surface(&id) {
                Ok(true) => Response::ok(format!("shown {id}")),
                Ok(false) => Response::ok(format!("hidden {id}")),
                Err(err) => Response::err(err),
            },
            Request::Dispatch {
                target,
                action,
                args,
            } => self.dispatch_target_action(&target, &action, &args),
            Request::Reload => {
                self.execute_action(ShellAction::ReloadTheme);
                Response::ok("reloaded")
            }
            Request::Quit => {
                self.execute_action(ShellAction::Quit);
                Response::ok("quitting")
            }
        }
    }

    fn dispatch_target_action(
        self: &Arc<Self>,
        target: &str,
        action: &str,
        args: &[String],
    ) -> Response {
        if target == "notifications" {
            let svc = self.hub.notifications();
            return match action {
                "ping" => Response::ok("ok"),
                "status" => {
                    let snap = svc.snapshot();
                    Response::ok_data(
                        "ok",
                        serde_json::json!({
                            "ownedDbus": snap.dbus_owned,
                            "ownerName": snap.owner_name,
                            "toasts": snap.active_toasts.len(),
                            "history": snap.history.len(),
                            "unread": snap.unread_count,
                            "doNotDisturb": snap.dnd,
                            "dnd": snap.dnd,
                            "mutedApps": snap.muted_apps,
                        }),
                    )
                }
                "dnd" => {
                    let dnd = match args
                        .first()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .as_deref()
                    {
                        None => svc.is_dnd(),
                        Some("on" | "true" | "1") => svc.set_dnd(true),
                        Some("off" | "false" | "0") => svc.set_dnd(false),
                        Some("toggle") => svc.toggle_dnd(),
                        Some(other) => {
                            return Response::err(format!(
                                "unknown dnd mode `{other}` (use on, off, or toggle)"
                            ));
                        }
                    };
                    Response::ok_data(
                        if dnd { "on" } else { "off" },
                        serde_json::json!({ "dnd": dnd }),
                    )
                }
                "dismiss" => match args.first().map(String::as_str) {
                    Some("--all" | "all") => {
                        let ids = svc.dismiss_all();
                        Response::ok_data(
                            "ok",
                            serde_json::json!({ "dismissed": ids.len(), "ids": ids }),
                        )
                    }
                    Some(query) => {
                        let trimmed = query.trim();
                        if let Ok(id) = trimmed.parse::<u32>()
                            && svc.dismiss(id)
                        {
                            return Response::ok_data("ok", serde_json::json!({ "id": id }));
                        }
                        let ids = svc.dismiss_by_summary(trimmed);
                        if ids.is_empty() {
                            Response::ok_data("none", serde_json::json!({ "dismissed": 0 }))
                        } else {
                            Response::ok_data(
                                "ok",
                                serde_json::json!({ "dismissed": ids.len(), "ids": ids }),
                            )
                        }
                    }
                    None => match svc.dismiss_newest() {
                        Some(id) => Response::ok_data("ok", serde_json::json!({ "id": id })),
                        None => Response::ok_data("none", serde_json::json!({ "dismissed": 0 })),
                    },
                },
                "invoke" => {
                    let id = match args.first() {
                        Some(raw) => match raw.trim().parse::<u32>() {
                            Ok(id) => Some(id),
                            Err(_) => {
                                return Response::err(format!("invalid notification id `{raw}`"));
                            }
                        },
                        None => None,
                    };
                    if self.invoke_notification_target(id) {
                        Response::ok("ok")
                    } else {
                        Response::ok("none")
                    }
                }
                "invoke-action" => {
                    let Some(raw_id) = args.first() else {
                        return Response::err("invoke-action requires <id> <key|index>");
                    };
                    let Ok(id) = raw_id.trim().parse::<u32>() else {
                        return Response::err(format!("invalid notification id `{raw_id}`"));
                    };
                    let Some(key_or_index) = args.get(1) else {
                        return Response::err("invoke-action requires <id> <key|index>");
                    };
                    if self.invoke_notification_action_target(id, key_or_index.trim()) {
                        Response::ok("ok")
                    } else {
                        Response::ok("none")
                    }
                }
                "keyboard" => match self.toggle_notification_keyboard_mode() {
                    Some(true) => Response::ok_data("on", serde_json::json!({ "keyboard": true })),
                    Some(false) => {
                        Response::ok_data("off", serde_json::json!({ "keyboard": false }))
                    }
                    None => Response::ok_data("none", serde_json::json!({ "keyboard": false })),
                },
                "toggle" => {
                    let open = self.toggle_notification_center();
                    Response::ok_data(
                        if open { "opened" } else { "closed" },
                        serde_json::json!({ "open": open }),
                    )
                }
                "history" => {
                    let history = svc.snapshot().history;
                    match serde_json::to_value(&history) {
                        Ok(data) => Response::ok_data("ok", data),
                        Err(err) => Response::err(err.to_string()),
                    }
                }
                "count" => {
                    let count = svc.snapshot().active_toasts.len();
                    Response::ok_data(count.to_string(), serde_json::json!({ "count": count }))
                }
                "expand" => {
                    let expanded = self.toggle_notification_expand();
                    Response::ok_data(
                        if expanded { "expanded" } else { "collapsed" },
                        serde_json::json!({ "expanded": expanded }),
                    )
                }
                "clear" => {
                    svc.clear_history();
                    Response::ok("cleared history")
                }
                "test" => {
                    let id = svc.send_test();
                    Response::ok_data("sent test notification", serde_json::json!({ "id": id }))
                }
                other => Response::err(format!("unknown notifications action `{other}`")),
            };
        }

        if target == "omarchy.bar" {
            return match action {
                "syncHidden" | "sync-hidden" => {
                    let hidden = self.sync_bar_hidden_from_disk();
                    Response::ok_data(
                        if hidden { "bar hidden" } else { "bar visible" },
                        serde_json::json!({ "hidden": hidden }),
                    )
                }
                "toggle" | "toggle-bar" => {
                    let hidden = self.toggle_bar_hidden();
                    Response::ok_data(
                        if hidden { "bar hidden" } else { "bar visible" },
                        serde_json::json!({ "hidden": hidden }),
                    )
                }
                "hide" => {
                    self.set_bar_hidden(true, true);
                    Response::ok_data("bar hidden", serde_json::json!({ "hidden": true }))
                }
                "show" => {
                    self.set_bar_hidden(false, true);
                    Response::ok_data("bar visible", serde_json::json!({ "hidden": false }))
                }
                other => Response::err(format!("unknown omarchy.bar action `{other}`")),
            };
        }

        if target == "shell" {
            return match action {
                "cycle-theme" => {
                    self.execute_action(ShellAction::CycleTheme);
                    Response::ok("cycled theme")
                }
                "toggle-floating" => {
                    self.execute_action(ShellAction::ToggleBarFloating);
                    Response::ok("toggled floating bar")
                }
                "toggle-bar" => {
                    let hidden = self.toggle_bar_hidden();
                    Response::ok_data(
                        if hidden { "bar hidden" } else { "bar visible" },
                        serde_json::json!({ "hidden": hidden }),
                    )
                }
                "sync-bar-hidden" => {
                    let hidden = self.sync_bar_hidden_from_disk();
                    Response::ok_data(
                        if hidden { "bar hidden" } else { "bar visible" },
                        serde_json::json!({ "hidden": hidden }),
                    )
                }
                "set-fullscreen" => {
                    let Some(monitor) = args.first() else {
                        return Response::err("missing monitor name argument");
                    };
                    let fullscreen = args
                        .get(1)
                        .is_none_or(|raw| matches!(raw.as_str(), "1" | "true" | "on" | "yes"));
                    self.set_monitor_fullscreen(monitor, fullscreen);
                    Response::ok(format!("fullscreen({monitor}) = {fullscreen}"))
                }
                "toggle-launcher" => {
                    let route = args.first().cloned().unwrap_or_else(|| "root".to_owned());
                    if let Some(now_visible) = self.toggle_launcher_route(&route) {
                        Response::ok(if now_visible { "opened" } else { "closed" })
                    } else {
                        self.dismiss_popouts_and_panels();
                        let snap = self.hub.snapshot();
                        self.sync_all_surfaces(&snap);
                        match self.hub.toggle_launcher(&route) {
                            Ok(msg) => Response::ok(msg),
                            Err(err) => Response::err(err.to_string()),
                        }
                    }
                }
                "settings" | "launcher-settings" => {
                    let page = args.first().map(String::as_str);
                    self.open_unified_settings(page);
                    Response::ok(match page {
                        Some(p) => format!("opened shell settings ({p})"),
                        None => "opened shell settings".to_owned(),
                    })
                }
                "toggle-dnd" => match self.hub.toggle_dnd() {
                    Ok(dnd) => Response::ok_data(
                        if dnd { "dnd on" } else { "dnd off" },
                        serde_json::json!({ "dnd": dnd }),
                    ),
                    Err(err) => Response::err(err.to_string()),
                },
                "dismiss-notification" => {
                    let all = args.first().is_some_and(|a| a == "all" || a == "--all");
                    match self.hub.dismiss_notification(all) {
                        Ok(()) => Response::ok(if all {
                            "dismissed all notifications"
                        } else {
                            "dismissed notification"
                        }),
                        Err(err) => Response::err(err.to_string()),
                    }
                }
                "invoke-notification" => {
                    if self.invoke_notification_target(None) {
                        Response::ok("invoked notification")
                    } else {
                        Response::ok("none")
                    }
                }
                "test-notification" => match self.hub.send_test_notification() {
                    Ok(id) => {
                        Response::ok_data("sent test notification", serde_json::json!({ "id": id }))
                    }
                    Err(err) => Response::err(err.to_string()),
                },
                "open-modal" => {
                    let Some(modal_id) = args.first() else {
                        return Response::err("missing modal id argument");
                    };
                    let parsed_args = match args.get(1) {
                        Some(raw) if !raw.trim().is_empty() => match serde_json::from_str(raw) {
                            Ok(val) => val,
                            Err(err) => {
                                return Response::err(format!("invalid modal args JSON: {err}"));
                            }
                        },
                        _ => serde_json::json!({}),
                    };
                    let monitor = args.get(2).map(String::as_str);
                    match self.open_modal(modal_id, parsed_args, monitor) {
                        Ok(opened) => Response::ok_data(
                            if opened {
                                "opened modal"
                            } else {
                                "modal open cancelled"
                            },
                            serde_json::json!({ "open": opened, "modal_id": modal_id }),
                        ),
                        Err(err) => Response::err(err),
                    }
                }
                "toggle-modal" => {
                    let Some(modal_id) = args.first() else {
                        return Response::err("missing modal id argument");
                    };
                    let parsed_args = match args.get(1) {
                        Some(raw) if !raw.trim().is_empty() => match serde_json::from_str(raw) {
                            Ok(val) => val,
                            Err(err) => {
                                return Response::err(format!("invalid modal args JSON: {err}"));
                            }
                        },
                        _ => serde_json::json!({}),
                    };
                    let monitor = args.get(2).map(String::as_str);
                    match self.toggle_modal(modal_id, parsed_args, monitor) {
                        Ok(opened) => Response::ok_data(
                            if opened {
                                "opened modal"
                            } else {
                                "closed modal"
                            },
                            serde_json::json!({ "open": opened, "modal_id": modal_id }),
                        ),
                        Err(err) => Response::err(err),
                    }
                }
                "close-modal" => {
                    let modal_id = args.first().map(String::as_str);
                    let closed = self.close_active_modal(modal_id, "ipc");
                    Response::ok_data(
                        if closed {
                            "closed modal"
                        } else {
                            "no active modal"
                        },
                        serde_json::json!({ "closed": closed }),
                    )
                }
                "workspace" => {
                    let Some(raw) = args.first() else {
                        return Response::err("missing workspace id argument");
                    };
                    match raw.parse::<i32>() {
                        Ok(id) => {
                            self.execute_action(ShellAction::SwitchWorkspace(id));
                            Response::ok(format!("switched to workspace {id}"))
                        }
                        Err(_) => Response::err(format!("invalid workspace id `{raw}`")),
                    }
                }
                other => Response::err(format!("unknown shell action `{other}`")),
            };
        }

        if target == LAUNCHER_SURFACE_ID {
            let Some(launcher) = self.launcher_handle() else {
                return Response::err("embedded launcher is not mounted");
            };
            return match action {
                "summon" | "show" => {
                    let route = args.first().map_or("root", String::as_str);
                    self.show_launcher_route(route);
                    Response::ok("opened")
                }
                "toggle" => {
                    let route = args.first().map_or("root", String::as_str);
                    let opened = self.toggle_launcher_route(route).unwrap_or(false);
                    Response::ok(if opened { "opened" } else { "closed" })
                }
                "close" | "hide" => {
                    launcher.hide();
                    let snap = self.hub.snapshot();
                    self.sync_all_surfaces(&snap);
                    Response::ok("closed")
                }
                "refresh" => {
                    launcher.refresh();
                    let snap = self.hub.snapshot();
                    self.sync_launcher_from_snapshot(&snap);
                    Response::ok("refreshed")
                }
                "pin" => {
                    let Some(id) = args.first() else {
                        return Response::err("missing item id argument");
                    };
                    launcher.pin(id.clone());
                    Response::ok(format!("pinned {id}"))
                }
                "unpin" => {
                    let Some(id) = args.first() else {
                        return Response::err("missing item id argument");
                    };
                    launcher.unpin(id.clone());
                    Response::ok(format!("unpinned {id}"))
                }
                "settings" => {
                    let page = args.first().map(String::as_str);
                    self.open_unified_settings(page);
                    Response::ok("opened settings")
                }
                "status" => Response::ok_data(
                    "ok",
                    serde_json::json!({
                        "embedded": true,
                        "visible": launcher.is_visible(),
                    }),
                ),
                other => Response::err(format!("unknown launcher action `{other}`")),
            };
        }

        if target == "settings" {
            return match action {
                "open" | "show" | "toggle" => {
                    let page = args.first().map(String::as_str);
                    self.open_unified_settings(page);
                    Response::ok(match page {
                        Some(p) => format!("opened shell settings ({p})"),
                        None => "opened shell settings".to_owned(),
                    })
                }
                other if SettingsPage::parse(other).is_some() => {
                    self.open_unified_settings(Some(other));
                    Response::ok(format!("opened shell settings ({other})"))
                }
                other => Response::err(format!("unknown settings action `{other}`")),
            };
        }

        let resolved_surface = {
            let guard = self
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.get(target) {
                Some(MountedSurfaceKind::Component(surface)) => Some(Arc::clone(surface)),
                None if target == "status-bar" => guard.values().find_map(|kind| match kind {
                    MountedSurfaceKind::Component(s) if s.spec.placement.is_bar() => {
                        Some(Arc::clone(s))
                    }
                    _ => None,
                }),
                _ => None,
            }
        };

        if let Some(surface) = resolved_surface {
            let action_owned = action.to_owned();
            let args_owned = args.to_vec();
            let (tx_reply, rx_reply) = std::sync::mpsc::channel();
            surface.handle.update(move |host, _| {
                let outcome = host
                    .component
                    .on_ipc(&action_owned, &args_owned, &host.dispatcher);
                let _ = tx_reply.send(outcome);
            });

            return match rx_reply.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(Ok(msg)) => Response::ok(msg),
                Ok(Err(err)) => Response::err(err),
                Err(_) => Response::err(format!("timed out dispatching `{action}` to `{target}`")),
            };
        }

        if let Some(ext_mgr) = &self.extensions {
            let json_args: Vec<serde_json::Value> = args
                .iter()
                .map(|a| serde_json::Value::String(a.clone()))
                .collect();
            let outcome = {
                let mut mgr = ext_mgr
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                mgr.on_ipc(target, action, json_args)
            };
            return match outcome {
                Ok(val) => {
                    let snap = self.hub.snapshot();
                    self.sync_all_surfaces(&snap);
                    if val.is_null() {
                        Response::ok("ok")
                    } else {
                        Response::ok_data("ok", val)
                    }
                }
                Err(LuauError::IpcTargetNotFound(_)) => {
                    Response::err(format!("unknown target `{target}`"))
                }
                Err(err) => Response::err(err.to_string()),
            };
        }

        Response::err(format!("unknown target `{target}`"))
    }

    /// Returns a handle to the native Wayland `ext-session-lock-v1` locker.
    #[must_use]
    pub fn session_locker(&self) -> &NativeSessionLocker {
        &self.session_locker
    }

    /// Pushes updated [`BackgroundState`] into Layer 0 [`BackgroundLayerManager`] (when active)
    /// and [`NativeSessionLocker`], deduplicating identical `(path, suspended, generation)` updates.
    pub fn sync_background_layer(&self, state: &BackgroundState) {
        let still_path = state.active_still_path().map(Path::to_path_buf);
        let key = (still_path.clone(), state.suspended, state.generation);
        {
            let mut last = self
                .last_synced_bg
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if last.as_ref() == Some(&key) {
                return;
            }
            *last = Some(key);
        }
        self.session_locker.set_wallpaper_path(still_path.clone());
        let guard = self
            .background_layer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(layer) = guard.as_ref() {
            layer.set_suspended(state.suspended);
            layer.set_image(still_path, !state.transition_active);
        }
    }

    /// Pushes theme & reduced-motion changes into [`NativeSessionLocker`] and Layer 0
    /// [`BackgroundLayerManager`].
    pub fn sync_theme_to_session_services(&self, snapshot: &ShellSnapshot) {
        self.session_locker.set_theme(&snapshot.theme);
        let fallback_rgb = theme_bg_rgb(&snapshot.theme);
        let reduce_motion = !snapshot.geometry.animations_enabled;
        let guard = self
            .background_layer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(layer) = guard.as_ref() {
            layer.set_fallback_color(fallback_rgb);
            layer.set_reduce_motion(reduce_motion);
        }
    }

    /// Shuts down session-owned runtime handles (`OmarchyCompatServer`, `BackgroundLayerManager`,
    /// `NativeSessionLocker`). Safe and idempotent to call multiple times.
    pub fn shutdown_session_services(&self) {
        let compat = self
            .omarchy_compat_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(compat);

        let bg = self
            .background_layer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(layer) = bg {
            layer.shutdown();
        }
        self.session_locker.shutdown();
    }

    /// Subscribes to [`NativeSessionLocker`] lock/unlock transitions so `IdleMonitor`'s locked
    /// flag stays accurate and extensions receive `"lock.changed"` events on every transition.
    pub fn attach_lock_state_sync(self: &Arc<Self>) {
        let ctrl_weak = Arc::downgrade(self);
        self.session_locker.on_lock_change(move |locked| {
            let Some(ctrl) = ctrl_weak.upgrade() else {
                return;
            };
            let _ = ctrl.hub.set_idle_monitor_locked(locked);
            ctrl.emit_extension_event_sync_or_queue(
                "lock.changed",
                serde_json::json!({ "locked": locked }),
            );
        });
    }

    /// Subscribes to `ServiceHub::polkit` so incoming system authentication or drive-unlock
    /// prompts automatically open the `runeshell.polkit` modal and close it once the queue clears.
    pub fn attach_polkit_auto_modal(self: &Arc<Self>) {
        let ctrl_weak = Arc::downgrade(self);
        self.hub.polkit().subscribe(move |snap| {
            let Some(ctrl) = ctrl_weak.upgrade() else {
                return;
            };
            // Check extension mutex lock state BEFORE calling `resolve_effective_extension_id`,
            // which acquires `extensions` and would deadlock if triggered from inside a Luau turn.
            let is_locked = ctrl
                .extensions
                .as_ref()
                .is_some_and(|ext| ext.try_lock().is_err());

            if let Some(active) = &snap.active {
                let args = match &active.kind {
                    PolkitPromptKind::DriveUnlock { device, label } => serde_json::json!({
                        "mode": "drive_unlock",
                        "cookie": active.cookie,
                        "device": device,
                        "label": label,
                        "message": active.message,
                    }),
                    PolkitPromptKind::Polkit => serde_json::json!({
                        "mode": "polkit",
                        "cookie": active.cookie,
                        "action_id": active.action_id,
                        "message": active.message,
                    }),
                };
                if is_locked {
                    let already_open = ctrl.active_modal().is_some_and(|m| {
                        m.ext_id == "runeshell.polkit" || m.ext_id == "omarchy.polkit"
                    });
                    if already_open {
                        return;
                    }
                    let hub = ctrl.hub.clone();
                    hub.spawn_blocking(move || {
                        if ctrl.hub.polkit().snapshot().active.is_none() {
                            return;
                        }
                        let target_id = ctrl.resolve_effective_extension_id("runeshell.polkit");
                        let still_open = ctrl.active_modal().is_some_and(|m| {
                            m.ext_id == target_id
                                || m.ext_id == "runeshell.polkit"
                                || m.ext_id == "omarchy.polkit"
                        });
                        if !still_open {
                            let _ = ctrl.open_modal(&target_id, args, None);
                        }
                    });
                } else {
                    let target_id = ctrl.resolve_effective_extension_id("runeshell.polkit");
                    let already_open = ctrl.active_modal().is_some_and(|m| {
                        m.ext_id == target_id
                            || m.ext_id == "runeshell.polkit"
                            || m.ext_id == "omarchy.polkit"
                    });
                    if !already_open {
                        let _ = ctrl.open_modal(&target_id, args, None);
                    }
                }
            } else if is_locked {
                let active_polkit_id = ctrl.active_modal().and_then(|m| {
                    (m.ext_id == "runeshell.polkit" || m.ext_id == "omarchy.polkit")
                        .then_some(m.ext_id)
                });
                if let Some(modal_id) = active_polkit_id {
                    let hub = ctrl.hub.clone();
                    hub.spawn_blocking(move || {
                        if ctrl.hub.polkit().snapshot().active.is_some() {
                            return;
                        }
                        let _ = ctrl.close_active_modal(Some(&modal_id), "polkit-cleared");
                    });
                }
            } else {
                let target_id = ctrl.resolve_effective_extension_id("runeshell.polkit");
                let active_polkit_id = ctrl.active_modal().and_then(|m| {
                    (m.ext_id == target_id
                        || m.ext_id == "runeshell.polkit"
                        || m.ext_id == "omarchy.polkit")
                        .then_some(m.ext_id)
                });
                if let Some(modal_id) = active_polkit_id {
                    let _ = ctrl.close_active_modal(Some(&modal_id), "polkit-cleared");
                }
            }
        });
    }

    /// Resolves a legacy or canonical extension ID against loaded extensions, honoring user
    /// overrides of legacy `omarchy.*` IDs before preferring canonical `runeshell.*` extensions.
    #[must_use]
    pub fn resolve_effective_extension_id(&self, raw_id: &str) -> String {
        let canonical = resolve_canonical_extension_id(raw_id);
        let legacy = legacy_extension_alias(canonical.as_ref());

        if let Some(ext_mgr) = &self.extensions {
            let mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(leg) = legacy
                && mgr.extension_source(leg) == Some(ManifestSource::User)
            {
                return leg.to_owned();
            }
            if mgr.extension_manifest(canonical.as_ref()).is_some()
                || mgr.resolve_modal_id(canonical.as_ref()).is_some()
            {
                return canonical.into_owned();
            }
            if let Some(leg) = legacy
                && (mgr.extension_manifest(leg).is_some() || mgr.resolve_modal_id(leg).is_some())
            {
                return leg.to_owned();
            }
            if let Some(modal_id) = mgr.resolve_modal_id(raw_id) {
                return modal_id;
            }
        }
        canonical.into_owned()
    }

    fn emit_extension_event_sync_or_queue(&self, topic: &'static str, payload: serde_json::Value) {
        if let Some(ext_mgr) = &self.extensions
            && let Ok(mut mgr) = ext_mgr.try_lock()
        {
            let notified = mgr.on_event(topic, payload);
            drop(mgr);
            if !notified.is_empty() {
                let snap = self.hub.snapshot();
                self.sync_all_surfaces(&snap);
            }
            return;
        }
        self.emit_extension_event(topic, payload);
    }

    fn call_extension_ipc_best_effort(
        &self,
        target: &str,
        action: &str,
        args: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value, LuauError> {
        let Some(ext_mgr) = &self.extensions else {
            return Err(LuauError::IpcTargetNotFound(target.to_owned()));
        };
        let resolved = self.resolve_effective_extension_id(target);
        let mut mgr = ext_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let res = match mgr.on_ipc(&resolved, action, args.clone()) {
            Err(LuauError::IpcTargetNotFound(_)) if resolved != target => {
                mgr.on_ipc(target, action, args)
            }
            other => other,
        };
        drop(mgr);
        if res.is_ok() {
            let snap = self.hub.snapshot();
            self.sync_all_surfaces(&snap);
        }
        res
    }

    fn dispatch_compat_extension_surface(
        self: &Arc<Self>,
        id: &str,
        payload_json: &str,
        mode: CompatSurfaceAction,
    ) -> OmarchyCompatReply {
        let payload = parse_compat_payload_json(payload_json);

        // Route `omarchy.menu` / `runeshell.menu-dialog`: dialog payloads go to
        // `runeshell.menu-dialog` modal, while menu routes go to the embedded Start Menu.
        // Hiding `omarchy.menu` closes BOTH the embedded launcher and any active menu-dialog modal.
        if id == "omarchy.menu" || id == "runeshell.menu-dialog" {
            let dialog_id = self.resolve_effective_extension_id("runeshell.menu-dialog");
            if mode == CompatSurfaceAction::Hide {
                if id == "omarchy.menu" {
                    let _ = self.hide_embedded_launcher_only();
                }
                let _ = self.close_active_modal(Some(&dialog_id), "ipc");
                let snap = self.hub.snapshot();
                self.sync_all_surfaces(&snap);
                return OmarchyCompatReply::ok_empty();
            }

            let is_dialog = id == "runeshell.menu-dialog" || is_menu_dialog_payload(&payload);
            if is_dialog {
                return match mode {
                    CompatSurfaceAction::Summon => match self.open_modal(&dialog_id, payload, None)
                    {
                        Ok(_) => OmarchyCompatReply::ok("ok"),
                        Err(_) => OmarchyCompatReply::ok_empty(),
                    },
                    CompatSurfaceAction::Toggle => {
                        match self.toggle_modal(&dialog_id, payload, None) {
                            Ok(_) => OmarchyCompatReply::ok_empty(),
                            Err(_) => OmarchyCompatReply::ok_empty(),
                        }
                    }
                    CompatSurfaceAction::Hide => unreachable!(),
                };
            }

            let route = payload
                .get("menu")
                .or_else(|| payload.get("route"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("root");

            return match mode {
                CompatSurfaceAction::Summon => {
                    if !self.show_launcher_route(route) {
                        let _ = self.hub.toggle_launcher(route);
                    }
                    OmarchyCompatReply::ok("ok")
                }
                CompatSurfaceAction::Toggle => {
                    if self.toggle_launcher_route(route).is_none() {
                        let _ = self.hub.toggle_launcher(route);
                    }
                    OmarchyCompatReply::ok_empty()
                }
                CompatSurfaceAction::Hide => unreachable!(),
            };
        }

        if id == "omarchy.bar" {
            match mode {
                CompatSurfaceAction::Summon => self.set_bar_hidden(false, true),
                CompatSurfaceAction::Toggle => {
                    let _ = self.toggle_bar_hidden();
                }
                CompatSurfaceAction::Hide => self.set_bar_hidden(true, true),
            }
            return match mode {
                CompatSurfaceAction::Summon => OmarchyCompatReply::ok("ok"),
                CompatSurfaceAction::Toggle | CompatSurfaceAction::Hide => {
                    OmarchyCompatReply::ok_empty()
                }
            };
        }

        if id == "omarchy.settings" || id == "settings" {
            let page = payload.get("page").and_then(serde_json::Value::as_str);
            match mode {
                CompatSurfaceAction::Summon | CompatSurfaceAction::Toggle => {
                    self.open_unified_settings(page);
                }
                CompatSurfaceAction::Hide => {
                    self.close_settings_window_if_open();
                }
            }
            return match mode {
                CompatSurfaceAction::Summon => OmarchyCompatReply::ok("ok"),
                CompatSurfaceAction::Toggle | CompatSurfaceAction::Hide => {
                    OmarchyCompatReply::ok_empty()
                }
            };
        }

        let target_id = self.resolve_effective_extension_id(id);
        let (is_modal, is_panel) = if let Some(ext_mgr) = &self.extensions {
            let mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let modal = mgr.resolve_modal_id(&target_id).is_some();
            let panel = mgr
                .extension_manifest(&target_id)
                .is_some_and(|m| m.has_kind(ExtensionKind::Panel));
            (modal, panel)
        } else {
            (false, false)
        };

        if is_modal {
            return match mode {
                CompatSurfaceAction::Summon => {
                    let _ = self.open_modal(&target_id, payload, None);
                    OmarchyCompatReply::ok("ok")
                }
                CompatSurfaceAction::Toggle => {
                    let _ = self.toggle_modal(&target_id, payload, None);
                    OmarchyCompatReply::ok_empty()
                }
                CompatSurfaceAction::Hide => {
                    let _ = self.close_active_modal(Some(&target_id), "ipc");
                    OmarchyCompatReply::ok_empty()
                }
            };
        }

        if is_panel {
            return match mode {
                CompatSurfaceAction::Summon => {
                    self.open_luau_popout(&target_id, None, false, None);
                    OmarchyCompatReply::ok("ok")
                }
                CompatSurfaceAction::Toggle => {
                    let _ = self.toggle_luau_popout(&target_id, None, false, None);
                    OmarchyCompatReply::ok_empty()
                }
                CompatSurfaceAction::Hide => {
                    self.close_luau_popout(Some(&target_id));
                    OmarchyCompatReply::ok_empty()
                }
            };
        }

        let ipc_action = match mode {
            CompatSurfaceAction::Summon => "summon",
            CompatSurfaceAction::Toggle => "toggle",
            CompatSurfaceAction::Hide => "hide",
        };
        let _ = self.call_extension_ipc_best_effort(&target_id, ipc_action, vec![payload]);
        match mode {
            CompatSurfaceAction::Summon => OmarchyCompatReply::ok("ok"),
            CompatSurfaceAction::Toggle | CompatSurfaceAction::Hide => {
                OmarchyCompatReply::ok_empty()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompatSurfaceAction {
    Summon,
    Toggle,
    Hide,
}

fn parse_compat_payload_json(payload_json: &str) -> serde_json::Value {
    let trimmed = payload_json.trim();
    if trimmed.is_empty() {
        return serde_json::json!({});
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| serde_json::json!({ "raw": trimmed }))
}

fn is_menu_dialog_payload(payload: &serde_json::Value) -> bool {
    let Some(obj) = payload.as_object() else {
        return false;
    };
    if let Some(mode) = obj.get("mode").and_then(serde_json::Value::as_str)
        && matches!(
            mode.trim().to_ascii_lowercase().as_str(),
            "select" | "confirm" | "input" | "dialog" | "menu-dialog" | "choice" | "keybindings"
        )
    {
        return true;
    }
    !obj.contains_key("menu")
        && !obj.contains_key("route")
        && (obj.contains_key("items") || obj.contains_key("prompt"))
}

fn format_compat_json_reply(val: serde_json::Value) -> String {
    match val {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s,
        other => other.to_string(),
    }
}

fn theme_bg_rgb(theme: &ShellTheme) -> [u8; 3] {
    let c = theme.look.kit.c.bg_base;
    let to_u8 = |v: f32| -> u8 {
        if v.is_finite() {
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        }
    };
    [to_u8(c.r), to_u8(c.g), to_u8(c.b)]
}

impl OmarchyCompatBackend for Arc<ShellController> {
    // -----------------------------------------------------------------------
    // `shell` target
    // -----------------------------------------------------------------------

    fn shell_ping(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn shell_desktop_ready(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("true")
    }

    fn shell_reload_config(&self) -> OmarchyCompatReply {
        self.hub.reload_config();
        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
        OmarchyCompatReply::ok("ok")
    }

    fn shell_rescan_plugins(&self) -> OmarchyCompatReply {
        if let Some(ext_mgr) = &self.extensions {
            let mut mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = mgr.discover_and_load();
        }
        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
        OmarchyCompatReply::ok_empty()
    }

    fn shell_reload_plugins(&self) -> OmarchyCompatReply {
        if let Some(ext_mgr) = &self.extensions {
            let mut mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = mgr.reload_all();
        }
        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
        OmarchyCompatReply::ok_empty()
    }

    fn shell_apply_theme(&self, _colors_b64: &str, _shell_b64: &str) -> OmarchyCompatReply {
        self.hub.reload_theme();
        let snap = self.hub.snapshot();
        self.sync_theme_to_session_services(&snap);
        self.sync_all_surfaces(&snap);
        OmarchyCompatReply::ok("ok")
    }

    fn shell_cycle_input(&self, _direction: &str) -> OmarchyCompatReply {
        match self
            .hub
            .query_domain("fcitx5", "cycle", serde_json::Value::Null)
        {
            Ok(_) => OmarchyCompatReply::ok("ok"),
            Err(_) => OmarchyCompatReply::ok("not running"),
        }
    }

    fn shell_summon(&self, id: &str, payload_json: &str) -> OmarchyCompatReply {
        self.dispatch_compat_extension_surface(id, payload_json, CompatSurfaceAction::Summon)
    }

    fn shell_toggle(&self, id: &str, payload_json: &str) -> OmarchyCompatReply {
        self.dispatch_compat_extension_surface(id, payload_json, CompatSurfaceAction::Toggle)
    }

    fn shell_hide(&self, id: &str) -> OmarchyCompatReply {
        self.dispatch_compat_extension_surface(id, "{}", CompatSurfaceAction::Hide)
    }

    fn shell_call(&self, id: &str, method: &str, arg: &str) -> OmarchyCompatReply {
        let args = if arg.is_empty() {
            Vec::new()
        } else {
            vec![arg.to_owned()]
        };
        let canonical = resolve_canonical_extension_id(id);
        match self.call_extension_ipc(canonical.as_ref(), method, &args) {
            OmarchyCompatReply::Ok(out) => OmarchyCompatReply::ok(out),
            OmarchyCompatReply::Skip => OmarchyCompatReply::ok("unknown"),
        }
    }

    fn shell_toggle_panel_at(&self, section: &str, index: &str) -> OmarchyCompatReply {
        let Ok(idx) = index.trim().parse::<usize>() else {
            return OmarchyCompatReply::ok("unknown");
        };
        let zone = match section.trim() {
            "left" => BarZone::Left,
            "centerBegin" | "center-begin" | "center_begin" => BarZone::CenterBegin,
            "center" => BarZone::Center,
            "centerEnd" | "center-end" | "center_end" => BarZone::CenterEnd,
            "right" => BarZone::Right,
            "tray" => BarZone::Tray,
            _ => return OmarchyCompatReply::ok("unknown"),
        };
        let snap = self.hub.snapshot();
        let Some(entry) = snap.config.bar.layout.zone(zone).get(idx) else {
            return OmarchyCompatReply::ok("unknown");
        };
        let target_id = self.resolve_effective_extension_id(&entry.id);
        let _ =
            self.dispatch_compat_extension_surface(&target_id, "{}", CompatSurfaceAction::Toggle);
        OmarchyCompatReply::ok(target_id)
    }

    fn shell_switch_background(&self, path: &str, _intro_path: &str) -> OmarchyCompatReply {
        let _ = self.background_set(path);
        OmarchyCompatReply::ok("ok")
    }

    fn shell_selected_background(&self) -> OmarchyCompatReply {
        let path = self
            .hub
            .background()
            .selected_background()
            .or_else(|| self.hub.theme_catalog().current_background())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        OmarchyCompatReply::ok(path)
    }

    fn shell_list_plugins(&self) -> OmarchyCompatReply {
        let cfg = self.hub.snapshot().config;
        let items: Vec<serde_json::Value> = if let Some(ext_mgr) = &self.extensions {
            let mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.list_extensions()
                .into_iter()
                .map(|summary| {
                    serde_json::json!({
                        "id": summary.id,
                        "name": summary.manifest.name,
                        "version": summary.manifest.version,
                        "enabled": !cfg.is_plugin_disabled(&summary.id),
                        "kinds": summary.manifest.kinds,
                        "source": summary.source,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        OmarchyCompatReply::ok(serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_owned()))
    }

    fn shell_set_plugin_enabled(&self, id: &str, enabled: bool) -> OmarchyCompatReply {
        let target_id = self.resolve_effective_extension_id(id);
        if let Err(err) = self.hub.update_shell_config(|cfg| {
            let before = cfg.disabled_plugins.clone();
            cfg.set_plugin_disabled(&target_id, !enabled);
            if id != target_id {
                cfg.set_plugin_disabled(id, !enabled);
            }
            if enabled {
                let canonical = resolve_canonical_extension_id(&target_id);
                cfg.set_plugin_disabled(canonical.as_ref(), false);
                if let Some(legacy) = legacy_extension_alias(canonical.as_ref()) {
                    cfg.set_plugin_disabled(legacy, false);
                }
            }
            cfg.disabled_plugins != before
        }) {
            tracing::warn!(plugin = %target_id, error = %err, "failed to persist plugin enabled state");
            return OmarchyCompatReply::ok("failed");
        }
        if let Some(ext_mgr) = &self.extensions {
            let mut mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = mgr.set_enabled(&target_id, enabled);
        }
        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
        OmarchyCompatReply::ok("ok")
    }

    fn shell_toggle_bar_transparency(&self) -> OmarchyCompatReply {
        let next_bg = match self.hub.snapshot().config.bar.background {
            BarBackground::Glassy => BarBackground::Opaque,
            BarBackground::Opaque | BarBackground::None => BarBackground::Glassy,
        };
        if let Err(err) = self.hub.update_shell_config(|cfg| {
            if cfg.bar.background == next_bg {
                false
            } else {
                cfg.bar.background = next_bg;
                true
            }
        }) {
            tracing::warn!(error = %err, "failed to persist bar transparency");
            return OmarchyCompatReply::ok("failed");
        }
        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
        let next = match next_bg {
            BarBackground::Opaque => "opaque",
            BarBackground::Glassy | BarBackground::None => "glassy",
        };
        OmarchyCompatReply::ok(next)
    }

    fn shell_list_shell_config(&self) -> OmarchyCompatReply {
        let json = self
            .hub
            .snapshot()
            .config
            .to_json_string_pretty()
            .unwrap_or_else(|_| "{}".to_owned());
        OmarchyCompatReply::ok(json)
    }

    fn shell_debug_bar_geometry(&self) -> OmarchyCompatReply {
        let outputs: Vec<OutputInfo> = self.outputs().into_values().collect();
        OmarchyCompatReply::ok(serde_json::to_string(&outputs).unwrap_or_else(|_| "[]".to_owned()))
    }

    // -----------------------------------------------------------------------
    // `lock` target
    // -----------------------------------------------------------------------

    fn lock_lock(&self) -> OmarchyCompatReply {
        let reply = self.session_locker.lock();
        if matches!(
            reply,
            crate::session_lock::LockRequestReply::Started
                | crate::session_lock::LockRequestReply::AlreadyLocked
        ) {
            let _ = self.hub.set_idle_monitor_locked(true);
        }
        OmarchyCompatReply::ok(reply.as_ipc_str())
    }

    fn lock_status(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(self.session_locker.status_json())
    }

    fn lock_is_locked(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(self.session_locker.is_locked_reply())
    }

    fn lock_wake(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(self.session_locker.wake())
    }

    // -----------------------------------------------------------------------
    // `idle` target
    // -----------------------------------------------------------------------

    fn idle_status(&self) -> OmarchyCompatReply {
        let json = self
            .hub
            .idle_monitor_status()
            .to_json()
            .unwrap_or_else(|_| r#"{"enabled":true,"stayAwake":false}"#.to_owned());
        OmarchyCompatReply::ok(json)
    }

    fn idle_enable(&self) -> OmarchyCompatReply {
        let st = self.hub.set_idle_monitor_enabled(true);
        OmarchyCompatReply::ok(if st.enabled { "enabled" } else { "disabled" })
    }

    fn idle_disable(&self) -> OmarchyCompatReply {
        let _ = self.hub.set_idle_monitor_enabled(false);
        OmarchyCompatReply::ok("disabled")
    }

    fn idle_toggle(&self) -> OmarchyCompatReply {
        let st = self.hub.toggle_idle_monitor_enabled();
        OmarchyCompatReply::ok(if st.enabled { "enabled" } else { "disabled" })
    }

    fn idle_debug(&self) -> OmarchyCompatReply {
        self.idle_status()
    }

    // -----------------------------------------------------------------------
    // `background` target
    // -----------------------------------------------------------------------

    fn background_set(&self, path: &str) -> OmarchyCompatReply {
        let state = self.hub.background().set(path);
        self.sync_background_layer(&state);
        OmarchyCompatReply::ok_empty()
    }

    fn background_set_instant(&self, path: &str) -> OmarchyCompatReply {
        let state = self.hub.background().set_instant(path);
        self.sync_background_layer(&state);
        OmarchyCompatReply::ok_empty()
    }

    fn background_refresh(&self) -> OmarchyCompatReply {
        let state = self.hub.background().refresh();
        self.sync_background_layer(&state);
        OmarchyCompatReply::ok_empty()
    }

    fn background_set_suspended(&self, suspended: bool) -> OmarchyCompatReply {
        let state = self.hub.background().set_suspended(suspended);
        self.sync_background_layer(&state);
        OmarchyCompatReply::ok_empty()
    }

    fn background_transition(&self, _from_path: &str, path: &str) -> OmarchyCompatReply {
        self.background_set(path)
    }

    fn background_theme_transition(
        &self,
        request: &BackgroundThemeTransitionRequest<'_>,
    ) -> OmarchyCompatReply {
        self.hub.reload_theme();
        let snap = self.hub.snapshot();
        self.sync_theme_to_session_services(&snap);
        let target = if !request.final_path.trim().is_empty() {
            request.final_path
        } else {
            request.path
        };
        if !target.trim().is_empty() {
            let _ = self.background_set(target);
        }
        OmarchyCompatReply::ok_empty()
    }

    // -----------------------------------------------------------------------
    // `media` target
    // -----------------------------------------------------------------------

    fn media_play_pause(&self) -> OmarchyCompatReply {
        let _ = self
            .hub
            .query_domain("mpris", "play_pause", serde_json::Value::Null);
        OmarchyCompatReply::ok("ok")
    }

    fn media_next(&self) -> OmarchyCompatReply {
        let _ = self
            .hub
            .query_domain("mpris", "next", serde_json::Value::Null);
        OmarchyCompatReply::ok("ok")
    }

    fn media_previous(&self) -> OmarchyCompatReply {
        let _ = self
            .hub
            .query_domain("mpris", "previous", serde_json::Value::Null);
        OmarchyCompatReply::ok("ok")
    }

    fn media_play(&self) -> OmarchyCompatReply {
        let _ = self
            .hub
            .query_domain("mpris", "play", serde_json::Value::Null);
        OmarchyCompatReply::ok("ok")
    }

    fn media_pause(&self) -> OmarchyCompatReply {
        let _ = self
            .hub
            .query_domain("mpris", "pause", serde_json::Value::Null);
        OmarchyCompatReply::ok("ok")
    }

    fn media_status(&self) -> OmarchyCompatReply {
        let json =
            serde_json::to_string(&self.hub.media().snapshot()).unwrap_or_else(|_| "{}".to_owned());
        OmarchyCompatReply::ok(json)
    }

    fn media_source_switch(&self) -> OmarchyCompatReply {
        let _ = self
            .hub
            .query_domain("mpris", "source_next", serde_json::Value::Null);
        OmarchyCompatReply::ok("ok")
    }

    fn media_source_switch_previous(&self) -> OmarchyCompatReply {
        let _ = self
            .hub
            .query_domain("mpris", "source_previous", serde_json::Value::Null);
        OmarchyCompatReply::ok("ok")
    }

    fn media_source_next(&self) -> OmarchyCompatReply {
        self.media_source_switch()
    }

    fn media_source_previous(&self) -> OmarchyCompatReply {
        self.media_source_switch_previous()
    }

    fn media_ping(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    // -----------------------------------------------------------------------
    // `notifications` target
    // -----------------------------------------------------------------------

    fn notifications_ping(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    fn notifications_is_dnd(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(if self.hub.notifications().is_dnd() {
            "on"
        } else {
            "off"
        })
    }

    fn notifications_toggle_dnd(&self) -> OmarchyCompatReply {
        let dnd = self.hub.notifications().toggle_dnd();
        OmarchyCompatReply::ok(if dnd { "on" } else { "off" })
    }

    fn notifications_set_dnd(&self, enabled: bool) -> OmarchyCompatReply {
        let dnd = self.hub.notifications().set_dnd(enabled);
        OmarchyCompatReply::ok(if dnd { "on" } else { "off" })
    }

    fn notifications_dismiss(&self, summary: &str) -> OmarchyCompatReply {
        let svc = self.hub.notifications();
        let trimmed = summary.trim();
        if let Ok(id) = trimmed.parse::<u32>()
            && svc.dismiss(id)
        {
            return OmarchyCompatReply::ok("ok");
        }
        let ids = svc.dismiss_by_summary(trimmed);
        OmarchyCompatReply::ok(if ids.is_empty() { "none" } else { "ok" })
    }

    fn notifications_dismiss_one(&self) -> OmarchyCompatReply {
        let dismissed = self.hub.notifications().dismiss_newest().is_some();
        OmarchyCompatReply::ok(if dismissed { "ok" } else { "none" })
    }

    fn notifications_dismiss_all(&self) -> OmarchyCompatReply {
        let _ = self.hub.notifications().dismiss_all();
        OmarchyCompatReply::ok("ok")
    }

    fn notifications_act(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(if self.invoke_notification_target(None) {
            "ok"
        } else {
            "none"
        })
    }

    fn notifications_invoke_last(&self) -> OmarchyCompatReply {
        self.notifications_act()
    }

    fn notifications_invoke_action(&self, index: usize) -> OmarchyCompatReply {
        let newest_id = self
            .hub
            .notifications()
            .snapshot()
            .active_toasts
            .first()
            .map(|t| t.id());
        let Some(id) = newest_id else {
            return OmarchyCompatReply::ok("none");
        };
        let key_or_idx = index.to_string();
        OmarchyCompatReply::ok(if self.invoke_notification_action_target(id, &key_or_idx) {
            "ok"
        } else {
            "none"
        })
    }

    fn notifications_keyboard(&self) -> OmarchyCompatReply {
        match self.toggle_notification_keyboard_mode() {
            Some(true) => OmarchyCompatReply::ok("on"),
            Some(false) => OmarchyCompatReply::ok("off"),
            None => OmarchyCompatReply::ok("none"),
        }
    }

    fn notifications_show_history(&self) -> OmarchyCompatReply {
        let _ = self.toggle_notification_center();
        OmarchyCompatReply::ok("ok")
    }

    fn notifications_count(&self) -> OmarchyCompatReply {
        let count = self.hub.notifications().snapshot().active_toasts.len();
        OmarchyCompatReply::ok(count.to_string())
    }

    fn notifications_expand(&self) -> OmarchyCompatReply {
        let expanded = self.toggle_notification_expand();
        OmarchyCompatReply::ok(if expanded { "expanded" } else { "collapsed" })
    }

    fn notifications_probe(&self) -> OmarchyCompatReply {
        let snap = self.hub.notifications().snapshot();
        OmarchyCompatReply::ok(
            serde_json::json!({
                "ownedDbus": snap.dbus_owned,
                "toasts": snap.active_toasts.len(),
                "history": snap.history.len(),
                "unread": snap.unread_count,
                "doNotDisturb": snap.dnd,
            })
            .to_string(),
        )
    }

    // -----------------------------------------------------------------------
    // `nightlight` target
    // -----------------------------------------------------------------------

    fn nightlight_refresh(&self) -> OmarchyCompatReply {
        let enabled = self.nightlight_enabled.load(Ordering::Acquire);
        self.emit_extension_event_sync_or_queue(
            "nightlight.changed",
            serde_json::json!({
                "enabled": enabled,
                "temperature": if enabled { 4000 } else { 6500 },
            }),
        );
        let _ = self.call_extension_ipc_best_effort("omarchy.indicators", "refresh", Vec::new());
        OmarchyCompatReply::ok_empty()
    }

    fn nightlight_toggle(&self) -> OmarchyCompatReply {
        let next = !self.nightlight_enabled.load(Ordering::Acquire);
        if next {
            self.nightlight_enable()
        } else {
            self.nightlight_disable()
        }
    }

    fn nightlight_enable(&self) -> OmarchyCompatReply {
        self.nightlight_enabled.store(true, Ordering::Release);
        if !self.hub.is_offline() {
            self.hub.spawn_blocking(|| {
                if let Ok(mut child) = std::process::Command::new("hyprsunset")
                    .args(["-t", "4000"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    let _ = child.wait();
                }
            });
        }
        let _ = self.nightlight_refresh();
        OmarchyCompatReply::ok("enabled")
    }

    fn nightlight_disable(&self) -> OmarchyCompatReply {
        self.nightlight_enabled.store(false, Ordering::Release);
        if !self.hub.is_offline() {
            self.hub.spawn_blocking(|| {
                let _ = std::process::Command::new("pkill")
                    .args(["-x", "hyprsunset"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            });
        }
        let _ = self.nightlight_refresh();
        OmarchyCompatReply::ok("disabled")
    }

    fn nightlight_status(&self) -> OmarchyCompatReply {
        let enabled = self.nightlight_enabled.load(Ordering::Acquire);
        OmarchyCompatReply::ok(
            serde_json::json!({
                "enabled": enabled,
                "temperature": if enabled { 4000 } else { 6500 },
            })
            .to_string(),
        )
    }

    // -----------------------------------------------------------------------
    // `battery` target
    // -----------------------------------------------------------------------

    fn battery_refresh_power_profile(&self) -> OmarchyCompatReply {
        let power = self.hub.power().snapshot();
        if let Ok(val) = serde_json::to_value(&power.power_profiles) {
            self.emit_extension_event_sync_or_queue("power_profiles.changed", val);
        }
        let _ = self.call_extension_ipc_best_effort("omarchy.power", "refresh", Vec::new());
        OmarchyCompatReply::ok_empty()
    }

    fn battery_refresh_charge_limit(&self) -> OmarchyCompatReply {
        let power = self.hub.power().snapshot();
        if let Ok(val) = serde_json::to_value(&power) {
            self.emit_extension_event_sync_or_queue("upower.changed", val);
        }
        let _ = self.call_extension_ipc_best_effort("omarchy.power", "refresh", Vec::new());
        OmarchyCompatReply::ok_empty()
    }

    fn battery_screen(&self, _screen_on: bool) -> OmarchyCompatReply {
        OmarchyCompatReply::ok_empty()
    }

    // -----------------------------------------------------------------------
    // `osd` target
    // -----------------------------------------------------------------------

    fn osd_show(&self, payload_json: &str) -> OmarchyCompatReply {
        let payload = parse_compat_payload_json(payload_json);
        self.osd_open.store(true, Ordering::Release);
        self.emit_extension_event_sync_or_queue("osd.show", payload.clone());
        let osd_id = self.resolve_effective_extension_id("runeshell.osd");
        let _ = self.call_extension_ipc_best_effort(&osd_id, "show", vec![payload]);
        OmarchyCompatReply::ok("ok")
    }

    fn osd_close(&self) -> OmarchyCompatReply {
        self.osd_open.store(false, Ordering::Release);
        self.emit_extension_event_sync_or_queue("osd.close", serde_json::json!({}));
        let osd_id = self.resolve_effective_extension_id("runeshell.osd");
        let _ = self.call_extension_ipc_best_effort(&osd_id, "close", Vec::new());
        OmarchyCompatReply::ok("ok")
    }

    fn osd_state(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok(if self.osd_open.load(Ordering::Acquire) {
            "open"
        } else {
            "closed"
        })
    }

    fn osd_ping(&self) -> OmarchyCompatReply {
        OmarchyCompatReply::ok("ok")
    }

    // -----------------------------------------------------------------------
    // Extension / plugin target forwarding
    // -----------------------------------------------------------------------

    fn call_extension_ipc(
        &self,
        target: &str,
        method: &str,
        args: &[String],
    ) -> OmarchyCompatReply {
        let resolved = self.resolve_effective_extension_id(target);

        // Special route: `omarchy.polkit unlockDrive <device> [label]`
        if (resolved == "runeshell.polkit" || resolved == "omarchy.polkit")
            && (method == "unlockDrive" || method == "unlock_drive")
        {
            let Some(device) = args.first().map(String::as_str).filter(|s| !s.is_empty()) else {
                return OmarchyCompatReply::Skip;
            };
            let label = args
                .get(1)
                .map(String::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(device);
            return match self.hub.polkit().unlock_drive(device, label) {
                Ok(cookie) => {
                    let modal_args = serde_json::json!({
                        "mode": "drive_unlock",
                        "device": device,
                        "label": label,
                        "cookie": cookie,
                    });
                    let _ = self.open_modal(&resolved, modal_args, None);
                    OmarchyCompatReply::ok("ok")
                }
                Err(err) => OmarchyCompatReply::ok(format!("error: {err}")),
            };
        }

        if resolved == "omarchy.bar" {
            return match self.dispatch_target("omarchy.bar", method, args) {
                Response::Ok { message, data } => {
                    if let Some(d) = data {
                        OmarchyCompatReply::ok(format_compat_json_reply(d))
                    } else {
                        OmarchyCompatReply::ok(message.unwrap_or_default())
                    }
                }
                Response::Err { .. } => OmarchyCompatReply::Skip,
            };
        }

        let json_args: Vec<serde_json::Value> = args
            .iter()
            .map(|a| serde_json::Value::String(a.clone()))
            .collect();
        match self.call_extension_ipc_best_effort(&resolved, method, json_args) {
            Ok(val) => OmarchyCompatReply::ok(format_compat_json_reply(val)),
            Err(LuauError::IpcTargetNotFound(_)) => OmarchyCompatReply::Skip,
            Err(err) => OmarchyCompatReply::ok(format!("error: {err}")),
        }
    }
}

fn align_tooltip_anchor_to_bar(
    monitor_rect: LogicalRect,
    bar_edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
) -> LogicalRect {
    let (ox, oy) = bar_surface_origin(bar_edge, bar_thickness, floating_margins, monitor_size);
    if bar_edge.is_horizontal() {
        LogicalRect {
            x: monitor_rect.x,
            y: oy,
            width: monitor_rect.width,
            height: bar_thickness,
        }
    } else {
        LogicalRect {
            x: ox,
            y: monitor_rect.y,
            width: bar_thickness,
            height: monitor_rect.height,
        }
    }
}

pub(crate) fn preferred_luau_panel_size(
    owner_id: &str,
    panel_id: Option<&str>,
    is_card: bool,
) -> (f32, f32) {
    match (owner_id, panel_id) {
        ("omarchy.clock", _) => (560.0, 560.0),
        ("omarchy.weather", _) => (480.0, 460.0),
        ("omarchy.elsewhen", _) => (340.0, 680.0),
        ("omarchy.media", _) => (320.0, 340.0),
        ("omarchy.tray", Some("dbusmenu")) => (232.0, 420.0),
        ("omarchy.tray", _) => (300.0, 420.0),
        ("io.github.ilkaydnc.omargb", _) => (400.0, 640.0),
        ("felixzsh.key-visualizer", _) => (250.0, 480.0),
        ("omarchy.network", _) => (440.0, 680.0),
        ("omarchy.monitor", _) => (380.0, 760.0),
        ("omarchy.mv7plus", _) => (380.0, 740.0),
        _ if is_card => (320.0, 380.0),
        _ => (380.0, 680.0),
    }
}

type DeferredComponentFactory = Box<dyn FnOnce(ShellDispatcher) -> Box<dyn ShellComponent> + Send>;

/// Top-level shell host (Quickshell `ShellRoot` equivalent) managing registered components,
/// the in-process embedded Start Menu overlay (`WI-07`), and the Unified Settings window (`WI-08`).
pub struct ShellHost {
    hub: ServiceHub,
    prefs: ShellPrefs,
    components: Vec<Box<dyn ShellComponent>>,
    deferred_components: Vec<DeferredComponentFactory>,
    bar_factory: Option<BarComponentFactory>,
    cutouts: Option<DisplayCutouts>,
    embedded_launcher: bool,
    extensions: Option<Arc<Mutex<ExtensionManager>>>,
    luau_bridge: Option<Arc<RealHostBridge>>,
    popups: Option<Arc<Mutex<PopupCoordinator>>>,
    active_modal: Option<ActiveModalState>,
    bar_anchors: Option<Arc<BarAnchorRegistry>>,
    tooltips: Arc<Mutex<Option<Arc<TooltipManager>>>>,
}

impl ShellHost {
    /// Creates a new [`ShellHost`] backed by `hub` with the in-process embedded Start Menu enabled
    /// by default.
    #[must_use]
    pub fn new(hub: ServiceHub) -> Self {
        Self {
            hub,
            prefs: ShellPrefs::default(),
            components: Vec::new(),
            deferred_components: Vec::new(),
            bar_factory: None,
            cutouts: None,
            embedded_launcher: true,
            extensions: None,
            luau_bridge: None,
            popups: None,
            active_modal: None,
            bar_anchors: None,
            tooltips: Arc::new(Mutex::new(None)),
        }
    }

    /// Returns a thread-safe tooltip synchronization callback wired directly into this host's
    /// [`TooltipManager`] once mounted on daemon start.
    ///
    /// Pass `is_panel = false` for status bars (including multi-monitor `with_bar_factory`
    /// instances) and `is_panel = true` for anchored panel surfaces so live re-renders update any
    /// currently visible or pending tooltip on that surface without clobbering tooltips on other
    /// monitors or surface kinds.
    #[must_use]
    pub fn tooltip_sync_callback(&self, is_panel: bool) -> TooltipSyncHook {
        let tooltips = Arc::clone(&self.tooltips);
        Arc::new(move |monitor_global_id, updates| {
            let tt = tooltips
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(tt) = tt {
                let _ = tt.sync_owner_texts_for_surface(monitor_global_id, is_panel, updates);
            }
        })
    }

    /// Configures whether the Start Menu overlay is mounted directly in-process (`true` by default).
    #[must_use]
    pub const fn with_embedded_launcher(mut self, enabled: bool) -> Self {
        self.embedded_launcher = enabled;
        self
    }

    /// Attaches a live `.luau` [`ExtensionManager`] surfaced in the Unified Settings window,
    /// wired to reactive [`ServiceHub`] events, IPC dispatch, and `inotify` live hot-reload.
    #[must_use]
    pub fn with_extension_manager(mut self, extensions: Arc<Mutex<ExtensionManager>>) -> Self {
        self.extensions = Some(extensions);
        self
    }

    /// Attaches a [`RealHostBridge`] that will be late-bound to the running [`ShellController`]
    /// on daemon start and shut down cleanly on exit.
    #[must_use]
    pub fn with_luau_bridge(mut self, bridge: Arc<RealHostBridge>) -> Self {
        self.luau_bridge = Some(bridge);
        self
    }

    /// Shares a pre-created [`PopupCoordinator`] between [`ShellController`] and `LuauPanelSurface`.
    #[must_use]
    pub fn with_popup_coordinator(mut self, popups: Arc<Mutex<PopupCoordinator>>) -> Self {
        self.popups = Some(popups);
        self
    }

    /// Shares a pre-created [`ActiveModalState`] between [`ShellController`] and
    /// `LuauModalSurface`.
    #[must_use]
    pub fn with_active_modal(mut self, active_modal: ActiveModalState) -> Self {
        self.active_modal = Some(active_modal);
        self
    }

    /// Shares a pre-created [`BarAnchorRegistry`] between [`ShellController`] and mounted bar
    /// components so popout panels align with live rendered widget positions.
    #[must_use]
    pub fn with_bar_anchors(mut self, anchors: Arc<BarAnchorRegistry>) -> Self {
        self.bar_anchors = Some(anchors);
        self
    }

    /// Configures initial [`ShellPrefs`].
    #[must_use]
    pub fn with_prefs(mut self, prefs: ShellPrefs) -> Self {
        self.prefs = prefs;
        self
    }

    /// Registers a per-monitor bar factory invoked automatically on `wl_output` hotplug add.
    #[must_use]
    pub fn with_bar_factory(
        mut self,
        factory: impl Fn(&OutputInfo) -> Box<dyn ShellComponent> + Send + Sync + 'static,
    ) -> Self {
        self.bar_factory = Some(Arc::new(factory));
        self
    }

    /// Overrides the hardware display cutouts table (defaults to reading
    /// `/usr/share/omarchy-platform/display-cutouts.json`).
    #[must_use]
    pub fn with_cutouts(mut self, cutouts: DisplayCutouts) -> Self {
        self.cutouts = Some(cutouts);
        self
    }

    /// Registers a [`ShellComponent`] surface to be hosted by the shell runtime.
    #[must_use]
    pub fn register<C: ShellComponent>(mut self, component: C) -> Self {
        self.components.push(Box::new(component));
        self
    }

    /// Registers a [`ShellComponent`] factory that receives the live [`ShellDispatcher`] once the
    /// daemon controller initializes (ideal for surfaces like `NotificationToastSurface` whose
    /// callbacks dispatch [`ShellAction`]s directly).
    #[must_use]
    pub fn register_with_dispatcher<C: ShellComponent>(
        mut self,
        factory: impl FnOnce(ShellDispatcher) -> C + Send + 'static,
    ) -> Self {
        self.deferred_components
            .push(Box::new(move |dispatcher| Box::new(factory(dispatcher))));
        self
    }

    /// Launches the warm multi-overlay Wayland layer-shell daemon and IPC control server.
    ///
    /// # Errors
    /// Returns an error if the IPC socket cannot bind or the Rune event loop fails.
    pub fn run_daemon(self, socket_override: Option<PathBuf>) -> Result<()> {
        let socket_path = socket_override.unwrap_or_else(default_socket_path);
        let listener = bind_listener(&socket_path)
            .with_context(|| format!("could not bind IPC socket at {}", socket_path.display()))?;

        rune::set_app_id(APP_ID);
        rune::warm_gpu(wgpu::Features::empty());

        let shell_fonts = crate::fonts::shell_fonts();
        let mut app = App::new(AppSpec {
            fonts: strata_kit::fonts::FONTS,
            families: shell_fonts.app_families(),
            ..AppSpec::new("RuneShell", (1.0, 1.0), || (), |_, _| el())
        })
        .windowless()
        .keep_running()
        .args(std::iter::empty::<String>());

        let app_handle = app.handle();
        let bar_off_path = bar_off_state_path();
        let initial_bar_hidden = is_bar_off_at(&bar_off_path);
        let socket_label = socket_path.file_name().map_or_else(
            || "runeshell.sock".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let socket_path_display = socket_path.display().to_string();
        let cutouts = self.cutouts.unwrap_or_else(DisplayCutouts::load_default);
        let initial_snap = self.hub.snapshot();

        let popups = self
            .popups
            .unwrap_or_else(|| Arc::new(Mutex::new(PopupCoordinator::new())));
        let active_modal = self
            .active_modal
            .unwrap_or_else(|| Arc::new(Mutex::new(None)));
        let bar_anchors = self
            .bar_anchors
            .unwrap_or_else(|| Arc::new(BarAnchorRegistry::new()));
        let tooltip_manager = Arc::new(TooltipManager::mount(
            &app_handle,
            Some(initial_snap.theme.look.clone()),
        ));
        tooltip_manager.set_style(
            initial_snap.theme.look.clone(),
            TOOLTIP_BORDER_WIDTH,
            initial_snap.geometry.corner_radius.max(0.0),
        );
        *self
            .tooltips
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tooltip_manager);
        let controller = Arc::new(ShellController {
            app: app_handle.clone(),
            hub: self.hub.clone(),
            prefs: Mutex::new(self.prefs.clone()),
            surfaces: Mutex::new(BTreeMap::new()),
            outputs: Mutex::new(BTreeMap::new()),
            bar_factory: self.bar_factory,
            bar_hidden: AtomicBool::new(initial_bar_hidden),
            bar_off_path,
            fullscreen_monitors: Mutex::new(BTreeSet::new()),
            bar_drag_active: AtomicBool::new(false),
            cutouts,
            socket_label: socket_label.clone(),
            socket_path_display,
            tooltips: self.tooltips,
            popups,
            active_modal,
            modal_open_gen: AtomicU64::new(0),
            bar_anchors,
            dispatcher: Mutex::new(None),
            settings_window: Arc::new(Mutex::new(None)),
            runtime_settings: Arc::new(Mutex::new(RuntimeShellSettings::default())),
            last_launcher_slices: Mutex::new(None),
            extensions: self.extensions.clone(),
            luau_bridge: self.luau_bridge.clone(),
            hot_reload: Mutex::new(None),
            service_events: Mutex::new(None),
            background_layer: Mutex::new(None),
            last_synced_bg: Mutex::new(None),
            session_locker: NativeSessionLocker::new(),
            omarchy_compat_server: Mutex::new(None),
            osd_open: AtomicBool::new(false),
            nightlight_enabled: AtomicBool::new(false),
            notification_toast_monitor: Mutex::new(None),
            notification_keyboard_mode: AtomicBool::new(false),
            notification_expanded: AtomicBool::new(false),
        });
        controller.attach_lock_state_sync();
        controller.sync_theme_to_session_services(&initial_snap);
        controller.sync_background_layer(&initial_snap.background);

        if let Some(bridge) = &self.luau_bridge {
            bridge.attach_controller(Arc::downgrade(&controller));
            if let Some(ext_mgr) = &self.extensions {
                bridge.attach_extensions(Arc::downgrade(ext_mgr));
            }
        }

        let dispatcher = {
            let ctrl = Arc::clone(&controller);
            ShellDispatcher::new(move |action| ctrl.execute_action(action))
        };
        *controller
            .dispatcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dispatcher.clone());

        // Subscribe to Rune's native Wayland display hotplug watch (`wl_output` + `zxdg_output_v1`)
        // and seed initial outputs once the event loop resumes on the UI thread.
        {
            let ctrl = Arc::clone(&controller);
            app = app.on_displays(move |event, _| {
                if let Some(out_event) = output_event_from_rune_display_event(event) {
                    ctrl.handle_output_event(out_event);
                }
            });
        }
        {
            let ctrl = Arc::clone(&controller);
            app_handle.update(move |_, _| {
                for display in rune::displays() {
                    if let Some(info) = output_info_from_rune_display(&display) {
                        ctrl.handle_output_event(OutputChangeEvent::Added(info));
                    }
                }
            });
        }

        let monitor_size = monitor_logical_size(&initial_snap.hyprland);
        let focused_monitor_name = initial_snap
            .hyprland
            .focused_monitor()
            .map(|m| m.name.clone());
        let mut all_components = self.components;
        for factory in self.deferred_components {
            all_components.push(factory(dispatcher.clone()));
        }
        let initial_visible: BTreeSet<String> = all_components
            .iter()
            .filter_map(|c| {
                let spec = c.spec();
                let show =
                    spec.visible_on_start && !(spec.placement.is_bar() && initial_bar_hidden);
                show.then(|| spec.id.to_owned())
            })
            .collect();

        let initial_bar_bleed = initial_snap.theme.effects.for_bar().max_bleed_px();
        let initial_floating_margins = {
            let rt = controller
                .runtime_settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (rt.floating_margin_x, rt.floating_margin_y)
        };
        let mut start_visible = Vec::new();
        for component in all_components {
            let spec = component.spec();
            let uses_dynamic_bar_thickness =
                bar_uses_dynamic_thickness(spec.placement, &initial_snap);
            let adjusted = controller.adjusted_placement_for_snapshot(
                spec.placement,
                &initial_snap,
                focused_monitor_name.as_deref(),
                uses_dynamic_bar_thickness,
            );
            let (_, mut options) = spec.overlay_options_for_size(monitor_size, &self.prefs);
            // Allow dynamic `KeyPolicy::Exclusive` <-> `KeyPolicy::None` via `request_keys()` /
            // `release_keys()` on the toast overlay while keeping `spec.keys == KeyPolicy::None`
            // so normal toast presentation never steals keyboard focus.
            if spec.id == NOTIFICATION_TOAST_SURFACE_ID {
                options.keys = KeyPolicy::Exclusive;
            }
            let bleed = if adjusted.is_bar() {
                initial_bar_bleed
            } else {
                0.0
            };
            let (size, resolved_place) =
                adjusted.resolve_with_bleed(monitor_size, &self.prefs, bleed);
            let initial_input = if adjusted.is_bar() {
                effective_bar_input_with_bleed(spec.input, false, false, initial_bar_bleed)
            } else {
                spec.input
            };
            let should_show =
                spec.visible_on_start && !(spec.placement.is_bar() && initial_bar_hidden);
            let wayland_layer = spec.wayland_layer();
            let exclusive_zone = spec.wayland_exclusive_zone_for(
                &adjusted,
                &self.prefs,
                should_show,
                initial_bar_hidden,
            );
            let span_edge = adjusted.span_edge();
            options.placement = Some(resolved_place);
            options.display = display_target_for_output(None);
            options.input = initial_input;

            let mut configured = OverlaySpec::new(spec.namespace, size, render_surface)
                .options(options)
                .wayland_layer(wayland_layer)
                .exclusive_zone(exclusive_zone)
                .span_edge(span_edge)
                .setup(setup_surface)
                .poll(poll_surface)
                .on_key(handle_surface_key);
            if spec.fit_height {
                configured = configured.fit_content_height();
            }

            let wants_clock_ticks = component.wants_clock_ticks();
            let host_state = SurfaceHost {
                component,
                ctx: SurfaceContext {
                    surface_id: spec.id,
                    snapshot: initial_snap.clone(),
                    prefs: self.prefs.clone(),
                    visible_surfaces: initial_visible.clone(),
                    preview_mode: false,
                    socket_label: socket_label.clone(),
                    monitor_name: focused_monitor_name.clone(),
                    monitor_global_id: None,
                    monitor_size,
                    floating_margins: initial_floating_margins,
                    bar_hidden: initial_bar_hidden,
                    under_fullscreen: false,
                    active_popout_owner: None,
                    elapsed_secs: 0.0,
                },
                dispatcher: dispatcher.clone(),
                animation_waker: None,
                animation_armed: AtomicBool::new(false),
            };

            let handle = app.overlay(configured, host_state);
            let visible = Arc::new(AtomicBool::new(should_show));
            if should_show {
                start_visible.push((spec, handle.clone()));
            }
            controller
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    spec.id.to_owned(),
                    MountedSurfaceKind::Component(Arc::new(MountedSurface {
                        id: spec.id.to_owned(),
                        spec,
                        uses_dynamic_bar_thickness,
                        wants_clock_ticks,
                        handle,
                        visible,
                        monitor_global_id: Mutex::new(None),
                        monitor_name: Mutex::new(focused_monitor_name.clone()),
                        last_display: Mutex::new(display_target_for_output(None)),
                        last_size: Mutex::new(size),
                        last_input: Mutex::new(initial_input),
                        last_placement: Mutex::new(Some(resolved_place)),
                        last_wayland_layer: Mutex::new(wayland_layer),
                        last_exclusive_zone: Mutex::new(exclusive_zone),
                        last_span_edge: Mutex::new(span_edge),
                    })),
                );
        }

        // Mount Start Menu directly in-process onto `ShellHost`'s single Rune `App<()>` (`WI-07`).
        if self.embedded_launcher {
            let top_inset = controller.compute_launcher_top_inset(&initial_snap);
            let callbacks = {
                let ctrl_vis = Arc::downgrade(&controller);
                let ctrl_settings = Arc::downgrade(&controller);
                let ctrl_modal = Arc::downgrade(&controller);
                let hub_focus = self.hub.clone();
                EmbeddedCallbacks {
                    on_visibility_changed: Arc::new(move |visible| {
                        if let Some(ctrl) = ctrl_vis.upgrade() {
                            ctrl.emit_extension_event(
                                "launcher.visibility",
                                serde_json::json!({ "visible": visible }),
                            );
                            let snap = ctrl.hub.snapshot();
                            ctrl.sync_all_surfaces(&snap);
                        }
                    }),
                    on_focus_window: Some(Arc::new(move |address: &str| {
                        let Some(client) = hub_focus.hyprland_client().cloned() else {
                            return false;
                        };
                        let addr = address.to_owned();
                        hub_focus.spawn_blocking(move || {
                            if let Err(err) = client.focus_window(&addr) {
                                tracing::debug!(
                                    address = %addr,
                                    error = %err,
                                    "failed to focus Hyprland window"
                                );
                            }
                        });
                        true
                    })),
                    on_open_settings: Some(Arc::new(move |page: Option<&str>| {
                        if let Some(ctrl) = ctrl_settings.upgrade() {
                            ctrl.open_unified_settings(page);
                        }
                    })),
                    on_open_modal: Some(Arc::new(
                        move |modal_id: &str, args: serde_json::Value| {
                            let Some(ctrl) = ctrl_modal.upgrade() else {
                                return false;
                            };
                            matches!(ctrl.open_modal(modal_id, args, None), Ok(true))
                        },
                    )),
                }
            };
            let launcher_handle = mount_overlay(
                &mut app,
                EmbeddedLauncherConfig {
                    top_inset,
                    external_theme_sync: true,
                    external_windows_sync: true,
                    manage_global_fonts: false,
                    callbacks,
                    ..EmbeddedLauncherConfig::default()
                },
            );
            controller
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    LAUNCHER_SURFACE_ID.to_owned(),
                    MountedSurfaceKind::Launcher(launcher_handle),
                );
        }

        // Reveal surfaces marked `visible_on_start` immediately once the loop mounts, and
        // reserve their Wayland layer-shell exclusive zones.
        for (spec, handle) in start_visible {
            handle.show();
            if spec.keys.takes_keys() {
                handle.request_keys();
            }
        }
        controller.sync_all_surfaces(&initial_snap);
        controller.sync_notification_toast_surface(&initial_snap);
        controller.sync_launcher_from_snapshot_inner(&initial_snap, true);

        // Wire reactive ServiceHub broadcasts to mounted bar/panel surfaces.
        // Skip 1s `ServiceSlice::Clock` ticks unless a mounted component explicitly requests them
        // (Luau extensions schedule their own wall-clock timers, avoiding idle 1Hz full-bar redraws).
        {
            let ctrl = Arc::clone(&controller);
            let last_slices = Arc::new(Mutex::new(Some(initial_snap.slices)));
            self.hub.subscribe(move |snapshot| {
                let changed = {
                    let mut guard = last_slices
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let prev = guard.unwrap_or(snapshot.slices);
                    *guard = Some(snapshot.slices);
                    snapshot.slices.changed_slices(&prev)
                };
                if changed.is_empty() {
                    return;
                }
                let style_changed = changed.contains(&ServiceSlice::Theme)
                    || changed.contains(&ServiceSlice::Geometry);
                if style_changed && let Some(tt) = ctrl.tooltip_manager() {
                    tt.set_style(
                        snapshot.theme.look.clone(),
                        TOOLTIP_BORDER_WIDTH,
                        snapshot.geometry.corner_radius.max(0.0),
                    );
                }
                if changed.contains(&ServiceSlice::Hyprland) && snapshot.hyprland.connected {
                    let fs_mons: BTreeSet<String> = snapshot
                        .hyprland
                        .fullscreen_monitors
                        .iter()
                        .filter(|(_, is_fs)| **is_fs)
                        .map(|(name, _)| name.clone())
                        .collect();
                    ctrl.sync_fullscreen_monitors(fs_mons);
                }
                if changed.contains(&ServiceSlice::Notifications) {
                    ctrl.sync_notification_toast_surface(snapshot);
                }
                let any_non_clock = changed.iter().any(|s| *s != ServiceSlice::Clock);
                let wants_clock = ctrl
                    .component_surfaces()
                    .iter()
                    .any(|s| s.wants_clock_ticks);
                if any_non_clock || wants_clock {
                    ctrl.sync_all_surfaces(snapshot);
                }
            });
        }
        // Wire reactive ServiceHub domain slices and `inotify` hot-reload to Luau extensions.
        if let Some(ext_mgr) = &self.extensions {
            if let Some(bridge) = &self.luau_bridge {
                wire_service_events_to_bridge(&self.hub, Arc::clone(bridge));
            } else {
                let svc_guard = wire_service_events_to_extensions(
                    &self.hub,
                    Arc::clone(ext_mgr),
                    Arc::downgrade(&controller),
                );
                *controller
                    .service_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(svc_guard);
            }
            let hot_reload = spawn_extension_hot_reload(
                self.hub.clone(),
                Arc::clone(ext_mgr),
                Arc::downgrade(&controller),
            );
            *controller
                .hot_reload
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = hot_reload;
        }
        // Wire embedded launcher updates selectively (excluding 1s Clock ticks).
        {
            let ctrl = Arc::clone(&controller);
            self.hub
                .subscribe_slices(LAUNCHER_SYNC_SLICES, move |snapshot| {
                    ctrl.sync_launcher_from_snapshot(snapshot);
                });
        }
        // Keep NativeSessionLocker and Layer 0 BackgroundLayerManager synced with theme/wallpaper
        // on separate slice subscriptions so Theme/Geometry updates never re-decode wallpaper.
        {
            let ctrl = Arc::clone(&controller);
            self.hub.subscribe_slices(
                &[ServiceSlice::Theme, ServiceSlice::Geometry],
                move |snapshot| {
                    ctrl.sync_theme_to_session_services(snapshot);
                },
            );
        }
        {
            let ctrl = Arc::clone(&controller);
            self.hub
                .subscribe_slices(&[ServiceSlice::Background], move |snapshot| {
                    ctrl.sync_background_layer(&snapshot.background);
                });
        }
        self.hub.start();

        // Coexistence / cutover gate: attempt to bind the `/usr/bin/omarchy-shell` compatibility
        // Unix socket. While Quickshell is still running it holds this socket and bind returns
        // `AlreadyInUse` — in that case defer Layer 0 background, compat socket, idle monitor,
        // clipboard watchers, and polkit agent cleanly until cutover.
        if !self.hub.is_offline() {
            let compat_sock = env::var_os("RUNESHELL_OMARCHY_COMPAT_SOCK")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(default_omarchy_compat_socket_path);
            if let Some(compat_path) = compat_sock {
                let router = OmarchyCompatRouter::new(Arc::clone(&controller));
                match OmarchyCompatServer::bind(&compat_path, router.into_handler()) {
                    Ok(server) => {
                        tracing::info!(
                            compat_socket = %compat_path.display(),
                            "acquired omarchy-shell compatibility socket; starting session-owned services"
                        );
                        *controller
                            .omarchy_compat_server
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(server);

                        if env::var("RUNESHELL_ENABLE_LAYER0_BG").ok().as_deref() != Some("0") {
                            let bg_snap = self.hub.snapshot();
                            let initial_path = bg_snap
                                .background
                                .active_still_path()
                                .map(Path::to_path_buf);
                            let layer = BackgroundLayerManager::start_with_fallback(theme_bg_rgb(
                                &bg_snap.theme,
                            ));
                            layer.set_reduce_motion(!bg_snap.geometry.animations_enabled);
                            layer.set_suspended(bg_snap.background.suspended);
                            layer.set_image(initial_path.clone(), true);
                            *controller
                                .last_synced_bg
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((
                                initial_path,
                                bg_snap.background.suspended,
                                bg_snap.background.generation,
                            ));
                            *controller
                                .background_layer
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(layer);
                        }

                        controller.attach_polkit_auto_modal();

                        let ctrl_lock = Arc::downgrade(&controller);
                        let hub_idle = self.hub.clone();
                        let idle_callbacks = IdleMonitorCallbacks::default()
                            .with_lock(move || {
                                if let Some(ctrl) = ctrl_lock.upgrade() {
                                    let _ = ctrl.session_locker.lock();
                                }
                            })
                            .with_status_change(move |_| {
                                hub_idle.notify_idle_changed();
                            });
                        self.hub.start_session_services(idle_callbacks);
                    }
                    Err(OmarchyCompatError::AlreadyInUse { path }) => {
                        tracing::info!(
                            compat_socket = %path.display(),
                            "Quickshell owns omarchy-shell socket; deferring Layer 0 background, compat socket, idle monitor, clipboard watchers, and polkit agent until cutover"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            compat_socket = %compat_path.display(),
                            error = %err,
                            "failed to bind omarchy-shell compatibility socket; deferring session-owned services"
                        );
                    }
                }
            }
        }

        spawn_ipc_server(listener, Arc::clone(&controller));

        sd_notify_ready("runeshell daemon active");
        tracing::info!(
            socket = %socket_path.display(),
            surfaces = controller.summaries().len(),
            hyprland_connected = initial_snap.hyprland.connected,
            bar_hidden = initial_bar_hidden,
            "runeshell daemon ready"
        );

        let run_result = app.try_run();

        if let Some(mut guard) = controller
            .hot_reload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            guard.stop();
        }
        if let Some(guard) = controller
            .service_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            guard.stop();
        }
        if let Some(bridge) = &controller.luau_bridge {
            bridge.shutdown();
        }
        if let Ok(mut guard) = controller.settings_window.lock()
            && let Some(win) = guard.take()
        {
            win.close();
        }
        if let Some(launcher) = controller.launcher_handle() {
            launcher.close();
        }
        let tt = controller
            .tooltips
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(tt) = tt {
            tt.close();
        }
        controller.shutdown_session_services();
        self.hub.stop();
        sd_notify_stopping();
        let _ = fs::remove_file(&socket_path);
        run_result.map_err(|err| anyhow!("runeshell daemon loop exited with error: {err}"))
    }

    /// Launches a standalone preview window hosting the registered components on a simulated
    /// desktop canvas (`mise run dev`).
    ///
    /// # Errors
    /// Returns an error if the Rune preview window cannot start.
    pub fn run_preview(self) -> Result<()> {
        let mut components = self.components;
        let noop = ShellDispatcher::noop();
        for factory in self.deferred_components {
            components.push(factory(noop.clone()));
        }
        crate::preview::run_preview(self.hub, self.prefs, components)
    }
}

fn setup_surface(host: &mut SurfaceHost, waker: rune::Waker) {
    host.animation_waker = Some(waker);
}

pub(crate) fn poll_surface(host: &mut SurfaceHost, clock: f64, tx: &mut Tx) -> bool {
    if host.component.needs_animation(&host.ctx) {
        host.animation_armed.store(true, Ordering::Relaxed);
        host.ctx.elapsed_secs = if clock.is_finite() { clock as f32 } else { 0.0 };
        tx.wake_after(Duration::from_millis(16));
        true
    } else {
        host.animation_armed.store(false, Ordering::Relaxed);
        false
    }
}

pub(crate) fn render_surface(host: &SurfaceHost, cx: &mut rune::Cx<SurfaceHost>) -> rune::El {
    let el = host.component.view(&host.ctx, cx);
    let needs = host.component.needs_animation(&host.ctx);
    let was_armed = host.animation_armed.swap(needs, Ordering::Relaxed);
    if needs
        && !was_armed
        && let Some(wake) = &host.animation_waker
    {
        wake();
    }
    el
}

fn handle_surface_key(host: &mut SurfaceHost, key: &KeyEvent, tx: &mut Tx) -> bool {
    host.component.on_key(&host.ctx, key, tx, &host.dispatcher)
}

/// Converts [`runeshell_services::HyprlandGeometry`] active border fields into a
/// [`LiveHyprlandBorder`] for the embedded Start Menu overlay.
#[must_use]
pub fn hyprland_border_from_geometry(
    geometry: &runeshell_services::HyprlandGeometry,
) -> Option<LiveHyprlandBorder> {
    if geometry.active_border.is_none() && geometry.active_border_size.is_none() {
        return None;
    }
    Some(LiveHyprlandBorder {
        gradient: geometry.active_border.clone(),
        int_color: None,
        border_size: geometry
            .active_border_size
            .and_then(|s| u16::try_from(s).ok()),
    })
}

/// Converts mapped Hyprland client records from zero-fork IPC into Start Menu [`OpenWindow`]s.
#[must_use]
pub fn convert_hyprland_clients_to_open_windows(clients: &[HyprlandClientInfo]) -> Vec<OpenWindow> {
    clients
        .iter()
        .filter(|c| {
            c.mapped
                && !c.hidden
                && !c.address.is_empty()
                && (!c.title.is_empty() || !c.class.is_empty())
        })
        .map(|c| {
            let title = if c.title.is_empty() {
                c.class.clone()
            } else {
                c.title.clone()
            };
            OpenWindow {
                address: c.address.clone(),
                title,
                class: c.class.clone(),
                workspace: c.workspace_name.clone(),
            }
        })
        .collect()
}

#[cfg(test)]
impl ShellController {
    /// Builds a headless [`ShellController`] with an embedded Start Menu overlay and optional
    /// components for deterministic unit tests without starting a Wayland event loop.
    pub(crate) fn headless_for_test(
        hub: ServiceHub,
        components: Vec<Box<dyn ShellComponent>>,
        embed_launcher: bool,
    ) -> (App<()>, Arc<Self>) {
        Self::headless_for_test_with_cutouts(
            hub,
            components,
            embed_launcher,
            DisplayCutouts::default(),
        )
    }

    /// Builds a headless [`ShellController`] with an explicit [`DisplayCutouts`] table.
    pub(crate) fn headless_for_test_with_cutouts(
        hub: ServiceHub,
        components: Vec<Box<dyn ShellComponent>>,
        embed_launcher: bool,
        cutouts: DisplayCutouts,
    ) -> (App<()>, Arc<Self>) {
        Self::headless_for_test_full(
            hub,
            components,
            embed_launcher,
            cutouts,
            None,
            Arc::new(Mutex::new(None)),
            None,
        )
    }

    /// Builds a headless [`ShellController`] with an attached [`ExtensionManager`] and shared
    /// [`ActiveModalState`] for testing standalone modal coordination, mutual exclusion, and IPC.
    pub(crate) fn headless_for_test_with_modal(
        hub: ServiceHub,
        components: Vec<Box<dyn ShellComponent>>,
        embed_launcher: bool,
        extensions: Arc<Mutex<ExtensionManager>>,
        active_modal: ActiveModalState,
    ) -> (App<()>, Arc<Self>) {
        Self::headless_for_test_full(
            hub,
            components,
            embed_launcher,
            DisplayCutouts::default(),
            Some(extensions),
            active_modal,
            None,
        )
    }

    /// Headless test helper with a per-monitor `bar_factory` for testing `OutputChangeEvent::Added`
    /// mounting and deduplication.
    pub(crate) fn headless_for_test_with_bar_factory(
        hub: ServiceHub,
        factory: impl Fn(&OutputInfo) -> Box<dyn ShellComponent> + Send + Sync + 'static,
    ) -> (App<()>, Arc<Self>) {
        Self::headless_for_test_full(
            hub,
            Vec::new(),
            false,
            DisplayCutouts::default(),
            None,
            Arc::new(Mutex::new(None)),
            Some(Arc::new(factory)),
        )
    }

    fn headless_for_test_full(
        hub: ServiceHub,
        components: Vec<Box<dyn ShellComponent>>,
        embed_launcher: bool,
        cutouts: DisplayCutouts,
        extensions: Option<Arc<Mutex<ExtensionManager>>>,
        active_modal: ActiveModalState,
        bar_factory: Option<BarComponentFactory>,
    ) -> (App<()>, Arc<Self>) {
        let mut app =
            App::new(AppSpec::new("TestShell", (1.0, 1.0), || (), |_, _| el())).windowless();
        let app_handle = app.handle();
        let initial_snap = hub.snapshot();
        let controller = Arc::new(Self {
            app: app_handle,
            hub: hub.clone(),
            prefs: Mutex::new(ShellPrefs::default()),
            surfaces: Mutex::new(BTreeMap::new()),
            outputs: Mutex::new(BTreeMap::new()),
            bar_factory,
            bar_hidden: AtomicBool::new(false),
            bar_off_path: PathBuf::from("/tmp/runeshell-test-bar-off"),
            fullscreen_monitors: Mutex::new(BTreeSet::new()),
            bar_drag_active: AtomicBool::new(false),
            cutouts,
            socket_label: "test.sock".to_owned(),
            socket_path_display: "/tmp/test.sock".to_owned(),
            tooltips: Arc::new(Mutex::new(Some(Arc::new(TooltipManager::headless())))),
            popups: Arc::new(Mutex::new(PopupCoordinator::new())),
            active_modal,
            modal_open_gen: AtomicU64::new(0),
            bar_anchors: Arc::new(BarAnchorRegistry::new()),
            dispatcher: Mutex::new(None),
            settings_window: Arc::new(Mutex::new(None)),
            runtime_settings: Arc::new(Mutex::new(RuntimeShellSettings::default())),
            last_launcher_slices: Mutex::new(None),
            extensions,
            luau_bridge: None,
            hot_reload: Mutex::new(None),
            service_events: Mutex::new(None),
            background_layer: Mutex::new(Some(BackgroundLayerManager::noop())),
            last_synced_bg: Mutex::new(None),
            session_locker: NativeSessionLocker::with_authenticator(
                Arc::new(runeshell_services::MockPamAuthenticator::accepting(
                    "test-password",
                )),
                crate::session_lock::LockRuntimeConfig {
                    palette: crate::session_lock::LockThemePalette::from_shell_theme(
                        &initial_snap.theme,
                    ),
                    wallpaper_path: None,
                    username: "testuser".to_owned(),
                },
            ),
            omarchy_compat_server: Mutex::new(None),
            osd_open: AtomicBool::new(false),
            nightlight_enabled: AtomicBool::new(false),
            notification_toast_monitor: Mutex::new(None),
            notification_keyboard_mode: AtomicBool::new(false),
            notification_expanded: AtomicBool::new(false),
        });
        controller.attach_lock_state_sync();

        let dispatcher = {
            let ctrl = Arc::clone(&controller);
            ShellDispatcher::new(move |action| ctrl.execute_action(action))
        };
        *controller
            .dispatcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dispatcher.clone());

        let initial_bar_bleed = initial_snap.theme.effects.for_bar().max_bleed_px();
        let initial_floating_margins = {
            let rt = controller
                .runtime_settings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (rt.floating_margin_x, rt.floating_margin_y)
        };
        for component in components {
            let spec = component.spec();
            let uses_dynamic_bar_thickness =
                bar_uses_dynamic_thickness(spec.placement, &initial_snap);
            let adjusted = controller.adjusted_placement_for_snapshot(
                spec.placement,
                &initial_snap,
                Some("DP-1"),
                uses_dynamic_bar_thickness,
            );
            let (_, mut options) =
                spec.overlay_options_for_size((1920.0, 1080.0), &ShellPrefs::default());
            let bleed = if adjusted.is_bar() {
                initial_bar_bleed
            } else {
                0.0
            };
            let (size, resolved_place) =
                adjusted.resolve_with_bleed((1920.0, 1080.0), &ShellPrefs::default(), bleed);
            let initial_input = if adjusted.is_bar() {
                effective_bar_input_with_bleed(spec.input, false, false, initial_bar_bleed)
            } else {
                spec.input
            };
            let wayland_layer = spec.wayland_layer();
            let exclusive_zone = spec.wayland_exclusive_zone_for(
                &adjusted,
                &ShellPrefs::default(),
                spec.visible_on_start,
                false,
            );
            let span_edge = adjusted.span_edge();
            options.placement = Some(resolved_place);
            options.input = initial_input;
            let configured = OverlaySpec::new(spec.namespace, size, render_surface)
                .options(options)
                .wayland_layer(wayland_layer)
                .exclusive_zone(exclusive_zone)
                .span_edge(span_edge)
                .setup(setup_surface)
                .poll(poll_surface);
            let wants_clock_ticks = component.wants_clock_ticks();
            let host_state = SurfaceHost {
                component,
                ctx: SurfaceContext {
                    surface_id: spec.id,
                    snapshot: initial_snap.clone(),
                    prefs: ShellPrefs::default(),
                    visible_surfaces: BTreeSet::new(),
                    preview_mode: false,
                    socket_label: "test.sock".to_owned(),
                    monitor_name: Some("DP-1".to_owned()),
                    monitor_global_id: None,
                    monitor_size: (1920.0, 1080.0),
                    floating_margins: initial_floating_margins,
                    bar_hidden: false,
                    under_fullscreen: false,
                    active_popout_owner: None,
                    elapsed_secs: 0.0,
                },
                dispatcher: dispatcher.clone(),
                animation_waker: None,
                animation_armed: AtomicBool::new(false),
            };
            let handle = app.overlay(configured, host_state);
            controller
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    spec.id.to_owned(),
                    MountedSurfaceKind::Component(Arc::new(MountedSurface {
                        id: spec.id.to_owned(),
                        spec,
                        uses_dynamic_bar_thickness,
                        wants_clock_ticks,
                        handle,
                        visible: Arc::new(AtomicBool::new(spec.visible_on_start)),
                        monitor_global_id: Mutex::new(None),
                        monitor_name: Mutex::new(Some("DP-1".to_owned())),
                        last_display: Mutex::new(DisplayTarget::Primary),
                        last_size: Mutex::new(size),
                        last_input: Mutex::new(initial_input),
                        last_placement: Mutex::new(Some(resolved_place)),
                        last_wayland_layer: Mutex::new(wayland_layer),
                        last_exclusive_zone: Mutex::new(exclusive_zone),
                        last_span_edge: Mutex::new(span_edge),
                    })),
                );
        }

        if embed_launcher {
            let top_inset = controller.compute_launcher_top_inset(&initial_snap);
            let launcher = mount_overlay(
                &mut app,
                EmbeddedLauncherConfig {
                    top_inset,
                    external_theme_sync: true,
                    manage_global_fonts: false,
                    ..EmbeddedLauncherConfig::default()
                },
            );
            controller
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    LAUNCHER_SURFACE_ID.to_owned(),
                    MountedSurfaceKind::Launcher(launcher),
                );
        }

        (app, controller)
    }

    /// Exposes `dispatch_ipc` for headless unit tests.
    pub(crate) fn dispatch_ipc_for_test(self: &Arc<Self>, req: Request) -> Response {
        self.dispatch_ipc(req)
    }

    /// Exposes `execute_action` for headless unit tests.
    pub(crate) fn execute_action_for_test(self: &Arc<Self>, action: ShellAction) {
        self.execute_action(action);
    }

    /// Returns the pending or visible [`TooltipRequest`] stored by [`TooltipManager`].
    pub(crate) fn latest_tooltip_request_for_test(&self) -> Option<TooltipRequest> {
        self.tooltip_manager()
            .and_then(|tt| tt.pending_or_visible_request())
    }

    /// Returns the last applied [`WaylandLayer`] for a mounted component surface in tests.
    pub(crate) fn surface_last_wayland_layer_for_test(&self, id: &str) -> Option<WaylandLayer> {
        let surface = self.component_surface(id)?;
        let layer = *surface
            .last_wayland_layer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(layer)
    }

    /// Returns the last applied [`ExclusiveZone`] for a mounted component surface in tests.
    pub(crate) fn surface_last_exclusive_zone_for_test(&self, id: &str) -> Option<ExclusiveZone> {
        let surface = self.component_surface(id)?;
        let zone = *surface
            .last_exclusive_zone
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(zone)
    }

    /// Returns the last applied [`OverlayPlacement`] for a mounted component surface in tests.
    pub(crate) fn surface_last_placement_for_test(&self, id: &str) -> Option<OverlayPlacement> {
        let surface = self.component_surface(id)?;
        *surface
            .last_placement
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns the last applied `span_edge` flag for a mounted component surface in tests.
    pub(crate) fn surface_last_span_edge_for_test(&self, id: &str) -> Option<bool> {
        let surface = self.component_surface(id)?;
        let span = *surface
            .last_span_edge
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(span)
    }

    /// Returns the last applied `(width, height)` for a mounted component surface in tests.
    pub(crate) fn surface_last_size_for_test(&self, id: &str) -> Option<(f32, f32)> {
        let surface = self.component_surface(id)?;
        let size = *surface
            .last_size
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(size)
    }

    /// Returns the last applied [`OverlayInput`] policy for a mounted component surface in tests.
    pub(crate) fn surface_last_input_for_test(&self, id: &str) -> Option<OverlayInput> {
        let surface = self.component_surface(id)?;
        let input = *surface
            .last_input
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(input)
    }

    /// Returns `(monitor_global_id, monitor_name)` for a mounted component surface in tests.
    pub(crate) fn surface_monitor_target_for_test(
        &self,
        id: &str,
    ) -> Option<(Option<u32>, Option<String>)> {
        let surface = self.component_surface(id)?;
        let gid = *surface
            .monitor_global_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let name = surface
            .monitor_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Some((gid, name))
    }

    /// Overrides `(monitor_global_id, monitor_name)` for a mounted component surface in tests.
    pub(crate) fn set_surface_monitor_target_for_test(
        &self,
        id: &str,
        gid: Option<u32>,
        name: Option<String>,
    ) {
        if let Some(surface) = self.component_surface(id) {
            *surface
                .monitor_global_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = gid;
            *surface
                .monitor_name
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = name;
        }
    }

    /// Exposes `sync_all_surfaces` for headless unit tests.
    pub(crate) fn sync_all_surfaces_for_test(&self, snap: &ShellSnapshot) {
        self.sync_all_surfaces(snap);
    }
}

fn spawn_ipc_server(listener: std::os::unix::net::UnixListener, controller: Arc<ShellController>) {
    let _ = thread::Builder::new()
        .name("runeshell-ipc".to_owned())
        .spawn(move || {
            for incoming in listener.incoming() {
                let mut stream = match incoming {
                    Ok(stream) => stream,
                    Err(err) => {
                        tracing::warn!(error = %err, "IPC accept error");
                        continue;
                    }
                };
                let request = match read_request(&stream) {
                    Ok(req) => req,
                    Err(err) => {
                        let _ = write_response(&mut stream, &Response::err(err.to_string()));
                        continue;
                    }
                };
                let response = controller.dispatch_ipc(request);
                if let Err(err) = write_response(&mut stream, &response) {
                    tracing::debug!(error = %err, "failed to write IPC response");
                }
            }
        });
}
