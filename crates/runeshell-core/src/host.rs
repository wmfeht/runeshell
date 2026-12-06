//! Multi-surface Wayland layer-shell daemon host built on a single warm Rune `App`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use rune::{
    App, AppHandle, AppSpec, DisplayTarget, KeyEvent, NativeDisplayId, OverlayHandle, OverlayInput,
    OverlaySpec, Tx, el,
};
use runeshell_ipc::{
    Request, Response, bind_listener, default_socket_path, read_request, sd_notify_ready,
    sd_notify_stopping, write_response,
};
use runeshell_services::{HokumSection, ServiceHub, ShellSnapshot};

use crate::APP_ID;
use crate::cutout::DisplayCutouts;
use crate::exclusive_zone::{ExclusiveZoneManager, OutputChangeEvent, OutputInfo};
use crate::overlay_host::{
    LogicalRect, PopupCoordinator, TooltipManager, TooltipRequest, display_target_for_output,
};
use crate::surface::{
    BarEdge, ShellAction, ShellComponent, ShellDispatcher, ShellPrefs, SurfaceContext, SurfaceHost,
    SurfacePlacement, SurfaceSpec, SurfaceSummary, monitor_logical_size,
};

/// Factory producing a per-monitor bar [`ShellComponent`] for each connected Wayland output.
pub type BarComponentFactory = Arc<dyn Fn(&OutputInfo) -> Box<dyn ShellComponent> + Send + Sync>;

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

/// Merges a strut's `zwlr_layer_surface_v1::Configure` dimensions into `base_size`, updating ONLY
/// the axis stretched across the monitor (`width` for horizontal edges, `height` for vertical
/// edges) and preserving the orthogonal monitor dimension so a 26px/28px bar thickness never
/// overwrites the screen size.
#[must_use]
pub fn merge_configure_size(
    base_size: (f32, f32),
    edge: BarEdge,
    configured_width: f32,
    configured_height: f32,
) -> (f32, f32) {
    if edge.is_horizontal() {
        let w = if configured_width.is_finite() && configured_width >= 320.0 {
            configured_width
        } else {
            base_size.0
        };
        (w, base_size.1)
    } else {
        let h = if configured_height.is_finite() && configured_height >= 240.0 {
            configured_height
        } else {
            base_size.1
        };
        (base_size.0, h)
    }
}

struct MountedSurface {
    id: String,
    spec: SurfaceSpec,
    handle: OverlayHandle<SurfaceHost>,
    visible: Arc<AtomicBool>,
    monitor_global_id: Option<u32>,
    monitor_name: Mutex<Option<String>>,
    last_size: Mutex<(f32, f32)>,
    last_input: Mutex<OverlayInput>,
}

/// Runtime controller coordinating mounted Wayland overlays, multi-monitor `wl_output` hotplug,
/// per-output exclusive-zone struts, `bar-off`, fullscreen passthrough, tooltips, and popups.
pub struct ShellController {
    app: AppHandle<()>,
    hub: ServiceHub,
    prefs: Mutex<ShellPrefs>,
    surfaces: Mutex<BTreeMap<String, Arc<MountedSurface>>>,
    struts: Mutex<Option<ExclusiveZoneManager>>,
    strut_configured: AtomicBool,
    outputs: Mutex<BTreeMap<u32, OutputInfo>>,
    fallback_output_axes: Mutex<(Option<f32>, Option<f32>)>,
    bar_factory: Option<BarComponentFactory>,
    bar_hidden: AtomicBool,
    bar_off_path: PathBuf,
    fullscreen_monitors: Mutex<BTreeSet<String>>,
    bar_drag_active: AtomicBool,
    cutouts: DisplayCutouts,
    socket_label: String,
    tooltips: Mutex<Option<Arc<TooltipManager>>>,
    popups: Mutex<PopupCoordinator>,
    dispatcher: Mutex<Option<ShellDispatcher>>,
}

impl ShellController {
    /// Returns the set of currently visible surface IDs.
    #[must_use]
    pub fn visible_set(&self) -> BTreeSet<String> {
        let guard = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .filter(|(_, surface)| surface.visible.load(Ordering::Acquire))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Returns serializable summaries of all mounted surfaces.
    #[must_use]
    pub fn summaries(&self) -> Vec<SurfaceSummary> {
        let guard = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .values()
            .map(|surface| SurfaceSummary {
                id: surface.id.clone(),
                namespace: surface.spec.namespace.to_owned(),
                visible: surface.visible.load(Ordering::Acquire),
            })
            .collect()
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

    /// Returns the bar widget ID currently owning an active popup or panel, if any.
    #[must_use]
    pub fn active_popout_owner(&self) -> Option<String> {
        self.popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned)
    }

    fn tooltip_manager(&self) -> Option<Arc<TooltipManager>> {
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
        let snap = self.hub.snapshot();
        let prefs = self
            .prefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let visible_surfaces = self.visible_set();
        let bar_hidden = self.bar_hidden.load(Ordering::Acquire);
        let active_popout_owner = self.active_popout_owner();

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
        let effective_input = if spec.placement.is_bar() {
            effective_bar_input(spec.input, under_fullscreen, drag_active)
        } else {
            spec.input
        };

        let placement = self.adjusted_placement(spec.placement, monitor_name.as_deref());
        let (size, mut options) = spec.overlay_options_for_size(monitor_size, &prefs);
        let (adj_size, adj_place) = placement.resolve_with_size(monitor_size, &prefs, false);
        options.display = display;
        options.placement = Some(adj_place);
        options.input = effective_input;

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
                bar_hidden,
                under_fullscreen,
                active_popout_owner,
            },
            dispatcher,
        };

        let handle = self.app.overlay(move || {
            let mut configured = OverlaySpec::new(namespace, adj_size, render_surface)
                .options(options)
                .on_key(handle_surface_key);
            if fit_height {
                configured = configured.fit_content_height();
            }
            (configured, host_state)
        });

        let should_show = spec.visible_on_start && !(spec.placement.is_bar() && bar_hidden);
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
            handle,
            visible,
            monitor_global_id,
            monitor_name: Mutex::new(monitor_name),
            last_size: Mutex::new(if adj_size.0 > 0.0 { adj_size } else { size }),
            last_input: Mutex::new(effective_input),
        });

        self.surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, mounted);

        self.sync_all_surfaces(&snap);
        Ok(())
    }

    /// Unmounts and closes a dynamically mounted surface by `id`, releasing any associated
    /// per-output exclusive-zone strut.
    pub fn unmount_surface(&self, id: &str) -> bool {
        let removed = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        let Some(surface) = removed else {
            return false;
        };

        surface.visible.store(false, Ordering::Release);
        let strut_mgr = self
            .struts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(mgr) = strut_mgr {
            mgr.remove_zone(&surface.id);
        }
        surface.handle.close();
        true
    }

    /// Dynamically updates [`OverlayInput`] (`None` / `Regions` / `All`) on a mounted surface or
    /// HUD overlay.
    ///
    /// # Errors
    /// Returns an error if `id` is not mounted.
    pub fn set_surface_input(&self, id: &str, input: OverlayInput) -> Result<(), String> {
        let surface = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or_else(|| format!("unknown surface `{id}`"))?;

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

    /// Sets global `bar-off` hidden state, optionally persisting the toggle file, setting
    /// `exclusive_zone = 0` on all struts, and hiding/showing bar surfaces.
    pub fn set_bar_hidden(&self, hidden: bool, persist: bool) {
        self.bar_hidden.store(hidden, Ordering::Release);
        if persist && let Err(err) = set_bar_off_at(&self.bar_off_path, hidden) {
            tracing::warn!(
                path = %self.bar_off_path.display(),
                error = %err,
                "failed to persist bar-off toggle state"
            );
        }

        let strut_mgr = self
            .struts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(mgr) = strut_mgr {
            mgr.set_hidden(hidden);
        }

        let bars: Vec<Arc<MountedSurface>> = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|s| s.spec.placement.is_bar())
            .cloned()
            .collect();

        for bar in bars {
            let show = !hidden;
            bar.visible.store(show, Ordering::Release);
            if show {
                bar.handle.show();
            } else {
                bar.handle.hide();
            }
        }

        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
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

    /// Handles `wl_output` hotplug and strut configure events from [`ExclusiveZoneManager`].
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
                    let component = factory(&info);
                    let display = DisplayTarget::Native(NativeDisplayId::Wayland(gid));
                    if let Err(err) = self.mount_component(bar_id, component, display, Some(&info))
                    {
                        tracing::debug!(output = %info.connector_name, error = %err, "per-monitor bar already mounted");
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
            OutputChangeEvent::Removed { global_name, .. } => {
                self.outputs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&global_name);
                {
                    let mut popups = self
                        .popups
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    popups.clear_bar_targets_for_monitor(Some(global_name));
                    popups.dismiss_for_monitor(global_name);
                }
                let bar_id = format!("bar:{global_name}");
                let _ = self.unmount_surface(&bar_id);
                let snap = self.hub.snapshot();
                self.sync_all_surfaces(&snap);
            }
            OutputChangeEvent::ConfigureSize {
                output_global_id,
                edge,
                width,
                height,
            } => {
                self.strut_configured.store(true, Ordering::Release);
                if let Some(gid) = output_global_id {
                    let mut outputs = self
                        .outputs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(info) = outputs.get_mut(&gid) {
                        let merged = merge_configure_size(info.logical_size(), edge, width, height);
                        info.logical_width = merged.0;
                        info.logical_height = merged.1;
                    }
                } else {
                    let mut axes = self
                        .fallback_output_axes
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if edge.is_horizontal() && width.is_finite() && width >= 320.0 {
                        axes.0 = Some(width);
                    } else if edge.is_vertical() && height.is_finite() && height >= 240.0 {
                        axes.1 = Some(height);
                    }
                }
                let snap = self.hub.snapshot();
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

    fn adjusted_placement(
        &self,
        placement: SurfacePlacement,
        monitor_name: Option<&str>,
    ) -> SurfacePlacement {
        let Some(connector) = monitor_name else {
            return placement;
        };
        match placement {
            SurfacePlacement::Bar { edge, height, .. } => {
                let raised =
                    self.cutouts
                        .effective_bar_size(connector, BarEdge::from(edge), height);
                placement.with_bar_thickness(raised)
            }
            SurfacePlacement::BarEdge {
                edge, thickness, ..
            } => {
                let raised = self.cutouts.effective_bar_size(connector, edge, thickness);
                placement.with_bar_thickness(raised)
            }
            other => other,
        }
    }

    fn sync_all_surfaces(&self, snapshot: &ShellSnapshot) {
        let prefs = self
            .prefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let visible_surfaces = self.visible_set();
        let bar_hidden = self.bar_hidden.load(Ordering::Acquire);
        let drag_active = self.bar_drag_active.load(Ordering::Acquire);
        let active_popout_owner = self.active_popout_owner();
        let outputs_map = self.outputs();
        let fallback_axes = *self
            .fallback_output_axes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mounted: Vec<Arc<MountedSurface>> = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();

        let strut_mgr = self
            .struts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        for surface in mounted {
            let next_snap = snapshot.clone();
            let next_prefs = prefs.clone();
            let next_visible = visible_surfaces.clone();
            let next_popout = active_popout_owner.clone();
            let is_visible = surface.visible.load(Ordering::Acquire);

            let matched_output = surface
                .monitor_global_id
                .and_then(|gid| outputs_map.get(&gid));

            let monitor_name = matched_output
                .map(|o| o.connector_name.clone())
                .or_else(|| {
                    surface
                        .monitor_name
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone()
                })
                .or_else(|| snapshot.hyprland.focused_monitor().map(|m| m.name.clone()));

            if let Some(name) = &monitor_name {
                *surface
                    .monitor_name
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(name.clone());
            }

            let monitor_size = if let Some(out) = matched_output {
                out.logical_size()
            } else {
                let base = monitor_logical_size(&snapshot.hyprland);
                (
                    fallback_axes.0.unwrap_or(base.0),
                    fallback_axes.1.unwrap_or(base.1),
                )
            };

            let under_fullscreen = monitor_name
                .as_deref()
                .is_some_and(|name| self.is_monitor_fullscreen(name));

            let adjusted = self.adjusted_placement(surface.spec.placement, monitor_name.as_deref());

            if let Some(mgr) = &strut_mgr
                && let Some((edge, zone_px)) = adjusted.exclusive_zone_edge(&prefs)
            {
                let effective_zone = if is_visible && !bar_hidden {
                    zone_px
                } else {
                    0
                };
                mgr.set_output_zone(
                    &surface.id,
                    surface.spec.namespace,
                    surface.monitor_global_id,
                    edge,
                    effective_zone,
                );
            }

            if adjusted.is_bar() {
                let strut_active =
                    is_visible && !bar_hidden && self.strut_configured.load(Ordering::Acquire);
                let (size, placement) =
                    adjusted.resolve_with_size(monitor_size, &prefs, strut_active);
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
                surface.handle.set_placement(Some(placement));
                if resized {
                    surface.handle.resize(size);
                }

                let desired_input =
                    effective_bar_input(surface.spec.input, under_fullscreen, drag_active);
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
            }

            let mon_gid = surface.monitor_global_id;
            surface.handle.update(move |host, _| {
                host.ctx.snapshot = next_snap;
                host.ctx.prefs = next_prefs;
                host.ctx.visible_surfaces = next_visible;
                host.ctx.monitor_name = monitor_name;
                host.ctx.monitor_global_id = mon_gid;
                host.ctx.monitor_size = monitor_size;
                host.ctx.bar_hidden = bar_hidden;
                host.ctx.under_fullscreen = under_fullscreen;
                host.ctx.active_popout_owner = next_popout;
            });
        }
    }

    fn set_surface_visible(&self, id: &str, show: bool) -> Result<bool, String> {
        let surface = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or_else(|| format!("unknown surface `{id}`"))?;

        let prev = surface.visible.swap(show, Ordering::AcqRel);
        if show {
            surface.handle.show();
            if surface.spec.keys.takes_keys() {
                surface.handle.request_keys();
            }
        } else {
            if surface.spec.keys.takes_keys() {
                surface.handle.release_keys();
            }
            surface.handle.hide();
        }
        let snap = self.hub.snapshot();
        self.sync_all_surfaces(&snap);
        Ok(prev != show)
    }

    fn toggle_surface(&self, id: &str) -> Result<bool, String> {
        let currently_visible = {
            let guard = self
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let surface = guard
                .get(id)
                .ok_or_else(|| format!("unknown surface `{id}`"))?;
            surface.visible.load(Ordering::Acquire)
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
                self.hub.notify_launcher_refresh();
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
                // Dismiss any open quick-panel drawer or popout before summoning the launcher.
                let _ = self.set_surface_visible("quick-panel", false);
                self.popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .dismiss();
                if let Err(err) = self.hub.toggle_launcher(&route) {
                    tracing::warn!(route = %route, error = %err, "failed to toggle startmenu launcher");
                }
            }
            ShellAction::OpenLauncherSettings => {
                let _ = self.set_surface_visible("quick-panel", false);
                if let Err(err) = self.hub.open_launcher_settings() {
                    tracing::warn!(error = %err, "failed to open launcher settings");
                }
            }
            ShellAction::ToggleDnd => {
                if let Err(err) = self.hub.toggle_dnd() {
                    tracing::warn!(error = %err, "failed to toggle Hokum Do Not Disturb");
                }
            }
            ShellAction::DismissNotification { all } => {
                if let Err(err) = self.hub.dismiss_notification(all) {
                    tracing::warn!(all, error = %err, "failed to dismiss Hokum notification");
                }
            }
            ShellAction::InvokeNotification => {
                if let Err(err) = self.hub.invoke_notification() {
                    tracing::warn!(error = %err, "failed to invoke Hokum notification");
                }
            }
            ShellAction::OpenHokum(section) => {
                let _ = self.set_surface_visible("quick-panel", false);
                if let Err(err) = self.hub.open_hokum(section) {
                    tracing::warn!(?section, error = %err, "failed to open Hokum");
                }
            }
            ShellAction::SendTestNotification => {
                if let Err(err) = self.hub.send_test_notification() {
                    tracing::warn!(error = %err, "failed to send test notification");
                }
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
                let now = Instant::now();
                if let Some(tt) = self.tooltip_manager() {
                    let _ = tt.dismiss(now, false);
                }
                let monitor_size = monitor_global_id
                    .and_then(|gid| self.outputs().get(&gid).map(OutputInfo::logical_size))
                    .unwrap_or_else(|| monitor_logical_size(&self.hub.snapshot().hyprland));
                self.popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .request_anchored_card(
                        owner_id,
                        LogicalRect::from_array(anchor_rect),
                        (320.0, 260.0),
                        monitor_size,
                        monitor_global_id,
                        now,
                    );
                let snap = self.hub.snapshot();
                self.sync_all_surfaces(&snap);
            }
            ShellAction::DismissPopout => {
                self.popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .dismiss();
                let snap = self.hub.snapshot();
                self.sync_all_surfaces(&snap);
            }
            ShellAction::ShowTooltip {
                owner_id,
                text,
                anchor_rect,
                monitor_global_id,
            } => {
                let monitor_size = monitor_global_id
                    .and_then(|gid| self.outputs().get(&gid).map(OutputInfo::logical_size))
                    .unwrap_or_else(|| monitor_logical_size(&self.hub.snapshot().hyprland));
                if let Some(tt) = self.tooltip_manager() {
                    let _ = tt.hover_enter(
                        TooltipRequest {
                            owner_id,
                            text,
                            anchor_rect: LogicalRect::from_array(anchor_rect),
                            bar_edge: BarEdge::Top,
                            monitor_size,
                            monitor_global_id,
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
                let tt = self
                    .tooltips
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(tt) = tt {
                    tt.close();
                }
                let mgr = self
                    .struts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(mgr) = mgr {
                    mgr.shutdown();
                }
                self.hub.quit_isolated_launcher();
                self.hub.stop();
                let mounted: Vec<Arc<MountedSurface>> = self
                    .surfaces
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .values()
                    .cloned()
                    .collect();
                for surface in mounted {
                    surface.visible.store(false, Ordering::Release);
                    surface.handle.close();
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
                    "hokum": snap.hokum,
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
                    let _ = self.set_surface_visible("quick-panel", false);
                    match self.hub.toggle_launcher(&route) {
                        Ok(msg) => Response::ok(msg),
                        Err(err) => Response::err(err.to_string()),
                    }
                }
                "launcher-settings" => {
                    let _ = self.set_surface_visible("quick-panel", false);
                    match self.hub.open_launcher_settings() {
                        Ok(()) => Response::ok("opened launcher settings"),
                        Err(err) => Response::err(err.to_string()),
                    }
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
                "invoke-notification" => match self.hub.invoke_notification() {
                    Ok(()) => Response::ok("invoked notification"),
                    Err(err) => Response::err(err.to_string()),
                },
                "open-hokum" => {
                    let raw = args.first().map_or("notifications", String::as_str);
                    let Some(section) = HokumSection::parse(raw) else {
                        return Response::err(format!(
                            "unknown Hokum section `{raw}` (use notifications, sound, or bt)"
                        ));
                    };
                    let _ = self.set_surface_visible("quick-panel", false);
                    match self.hub.open_hokum(section) {
                        Ok(()) => Response::ok(format!("opened hokum ({raw})")),
                        Err(err) => Response::err(err.to_string()),
                    }
                }
                "test-notification" => match self.hub.send_test_notification() {
                    Ok(()) => Response::ok("sent test notification"),
                    Err(err) => Response::err(err.to_string()),
                },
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

        let Some(surface) = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(target)
            .cloned()
        else {
            return Response::err(format!("unknown target `{target}`"));
        };

        let action_owned = action.to_owned();
        let args_owned = args.to_vec();
        let (tx_reply, rx_reply) = std::sync::mpsc::channel();
        surface.handle.update(move |host, _| {
            let outcome = host
                .component
                .on_ipc(&action_owned, &args_owned, &host.dispatcher);
            let _ = tx_reply.send(outcome);
        });

        match rx_reply.recv_timeout(std::time::Duration::from_secs(1)) {
            Ok(Ok(msg)) => Response::ok(msg),
            Ok(Err(err)) => Response::err(err),
            Err(_) => Response::err(format!("timed out dispatching `{action}` to `{target}`")),
        }
    }
}

/// Top-level shell host (Quickshell `ShellRoot` equivalent) managing registered components.
pub struct ShellHost {
    hub: ServiceHub,
    prefs: ShellPrefs,
    components: Vec<Box<dyn ShellComponent>>,
    bar_factory: Option<BarComponentFactory>,
    cutouts: Option<DisplayCutouts>,
}

impl ShellHost {
    /// Creates a new [`ShellHost`] backed by `hub`.
    #[must_use]
    pub fn new(hub: ServiceHub) -> Self {
        Self {
            hub,
            prefs: ShellPrefs::default(),
            components: Vec::new(),
            bar_factory: None,
            cutouts: None,
        }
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

        let mut app = App::new(AppSpec {
            fonts: strata_kit::fonts::FONTS,
            families: strata_kit::fonts::FAMILIES,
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
        let cutouts = self.cutouts.unwrap_or_else(DisplayCutouts::load_default);
        let initial_snap = self.hub.snapshot();

        let controller = Arc::new(ShellController {
            app: app_handle.clone(),
            hub: self.hub.clone(),
            prefs: Mutex::new(self.prefs.clone()),
            surfaces: Mutex::new(BTreeMap::new()),
            struts: Mutex::new(None),
            strut_configured: AtomicBool::new(false),
            outputs: Mutex::new(BTreeMap::new()),
            fallback_output_axes: Mutex::new((None, None)),
            bar_factory: self.bar_factory,
            bar_hidden: AtomicBool::new(initial_bar_hidden),
            bar_off_path,
            fullscreen_monitors: Mutex::new(BTreeSet::new()),
            bar_drag_active: AtomicBool::new(false),
            cutouts,
            socket_label: socket_label.clone(),
            tooltips: Mutex::new(Some(Arc::new(TooltipManager::mount(
                &app_handle,
                Some(initial_snap.theme.look.clone()),
            )))),
            popups: Mutex::new(PopupCoordinator::new()),
            dispatcher: Mutex::new(None),
        });

        let dispatcher = {
            let ctrl = Arc::clone(&controller);
            ShellDispatcher::new(move |action| ctrl.execute_action(action))
        };
        *controller
            .dispatcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dispatcher.clone());

        let strut_manager = {
            let ctrl = Arc::clone(&controller);
            ExclusiveZoneManager::start(move |event| {
                ctrl.handle_output_event(event);
            })
        };
        if initial_bar_hidden {
            strut_manager.set_hidden(true);
        }
        *controller
            .struts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(strut_manager);

        let monitor_size = monitor_logical_size(&initial_snap.hyprland);
        let focused_monitor_name = initial_snap
            .hyprland
            .focused_monitor()
            .map(|m| m.name.clone());
        let initial_visible: BTreeSet<String> = self
            .components
            .iter()
            .filter_map(|c| {
                let spec = c.spec();
                let show =
                    spec.visible_on_start && !(spec.placement.is_bar() && initial_bar_hidden);
                show.then(|| spec.id.to_owned())
            })
            .collect();

        let mut start_visible = Vec::new();
        for component in self.components {
            let spec = component.spec();
            let adjusted =
                controller.adjusted_placement(spec.placement, focused_monitor_name.as_deref());
            let (_, mut options) = spec.overlay_options_for_size(monitor_size, &self.prefs);
            let (size, resolved_place) =
                adjusted.resolve_with_size(monitor_size, &self.prefs, false);
            options.placement = Some(resolved_place);
            options.display = display_target_for_output(None);

            let mut configured = OverlaySpec::new(spec.namespace, size, render_surface)
                .options(options)
                .on_key(handle_surface_key);
            if spec.fit_height {
                configured = configured.fit_content_height();
            }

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
                    bar_hidden: initial_bar_hidden,
                    under_fullscreen: false,
                    active_popout_owner: None,
                },
                dispatcher: dispatcher.clone(),
            };

            let handle = app.overlay(configured, host_state);
            let should_show =
                spec.visible_on_start && !(spec.placement.is_bar() && initial_bar_hidden);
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
                    Arc::new(MountedSurface {
                        id: spec.id.to_owned(),
                        spec,
                        handle,
                        visible,
                        monitor_global_id: None,
                        monitor_name: Mutex::new(focused_monitor_name.clone()),
                        last_size: Mutex::new(size),
                        last_input: Mutex::new(spec.input),
                    }),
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

        // Wire reactive ServiceHub broadcasts to all mounted overlays.
        {
            let ctrl = Arc::clone(&controller);
            self.hub.subscribe(move |snapshot| {
                if let Some(tt) = ctrl.tooltip_manager() {
                    tt.set_style(snapshot.theme.look.clone(), 1.0, 0.0);
                }
                ctrl.sync_all_surfaces(snapshot);
            });
        }
        self.hub.start();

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

        let tt = controller
            .tooltips
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(tt) = tt {
            tt.close();
        }
        let mgr = controller
            .struts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mgr) = mgr {
            mgr.shutdown();
        }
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
        crate::preview::run_preview(self.hub, self.prefs, self.components)
    }
}

fn render_surface(host: &SurfaceHost, cx: &mut rune::Cx<SurfaceHost>) -> rune::El {
    host.component.view(&host.ctx, cx)
}

fn handle_surface_key(host: &mut SurfaceHost, key: &KeyEvent, tx: &mut Tx) -> bool {
    host.component.on_key(&host.ctx, key, tx, &host.dispatcher)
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
