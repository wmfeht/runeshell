//! Multi-surface Wayland layer-shell daemon host built on a single warm Rune `App`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result, anyhow};
use rune::{App, AppHandle, AppSpec, KeyEvent, OverlayHandle, OverlaySpec, Tx, el};
use runeshell_ipc::{
    Request, Response, bind_listener, default_socket_path, read_request, sd_notify_ready,
    sd_notify_stopping, write_response,
};
use runeshell_services::{HokumSection, ServiceHub, ShellSnapshot};

use crate::APP_ID;
use crate::exclusive_zone::ExclusiveZoneManager;
use crate::surface::{
    ShellAction, ShellComponent, ShellDispatcher, ShellPrefs, SurfaceContext, SurfaceHost,
    SurfacePlacement, SurfaceSpec, SurfaceSummary, monitor_logical_width,
};

struct MountedSurface {
    spec: SurfaceSpec,
    handle: OverlayHandle<SurfaceHost>,
    visible: Arc<AtomicBool>,
    last_size: Mutex<(f32, f32)>,
}

struct ShellController {
    app: AppHandle<()>,
    hub: ServiceHub,
    prefs: Mutex<ShellPrefs>,
    surfaces: Mutex<BTreeMap<String, Arc<MountedSurface>>>,
    struts: Mutex<Option<ExclusiveZoneManager>>,
    strut_configured: AtomicBool,
    output_width: Mutex<Option<f32>>,
}

impl ShellController {
    fn visible_set(&self) -> BTreeSet<String> {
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

    fn summaries(&self) -> Vec<SurfaceSummary> {
        let guard = self
            .surfaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .values()
            .map(|surface| SurfaceSummary {
                id: surface.spec.id.to_owned(),
                namespace: surface.spec.namespace.to_owned(),
                visible: surface.visible.load(Ordering::Acquire),
            })
            .collect()
    }

    fn sync_all_surfaces(&self, snapshot: &ShellSnapshot) {
        let prefs = self
            .prefs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let visible_surfaces = self.visible_set();
        let live_output_w = *self
            .output_width
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let monitor_w = live_output_w.unwrap_or_else(|| monitor_logical_width(&snapshot.hyprland));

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
            let is_visible = surface.visible.load(Ordering::Acquire);

            if let Some(mgr) = &strut_mgr
                && let Some((edge, zone_px)) = surface.spec.placement.exclusive_zone(&prefs)
            {
                let effective_zone = if is_visible { zone_px } else { 0 };
                mgr.set_zone(
                    surface.spec.id,
                    surface.spec.namespace,
                    edge,
                    effective_zone,
                );
            }

            if matches!(surface.spec.placement, SurfacePlacement::Bar { .. }) {
                let strut_active = is_visible && self.strut_configured.load(Ordering::Acquire);
                let (size, placement) =
                    surface
                        .spec
                        .placement
                        .resolve(monitor_w, &prefs, strut_active);
                let mut last = surface
                    .last_size
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if (last.0 - size.0).abs() > 0.5 || (last.1 - size.1).abs() > 0.5 {
                    *last = size;
                    surface.handle.set_placement(Some(placement));
                    surface.handle.resize(size);
                } else {
                    surface.handle.set_placement(Some(placement));
                }
            }

            surface.handle.update(move |host, _| {
                host.ctx.snapshot = next_snap;
                host.ctx.prefs = next_prefs;
                host.ctx.visible_surfaces = next_visible;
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
            ShellAction::ToggleLauncher { route } => {
                // Dismiss any open quick-panel drawer before summoning the fullscreen launcher.
                let _ = self.set_surface_visible("quick-panel", false);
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
            ShellAction::Quit => {
                if let Some(mgr) = self
                    .struts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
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
}

impl ShellHost {
    /// Creates a new [`ShellHost`] backed by `hub`.
    #[must_use]
    pub fn new(hub: ServiceHub) -> Self {
        Self {
            hub,
            prefs: ShellPrefs::default(),
            components: Vec::new(),
        }
    }

    /// Configures initial [`ShellPrefs`].
    #[must_use]
    pub fn with_prefs(mut self, prefs: ShellPrefs) -> Self {
        self.prefs = prefs;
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
        let controller = Arc::new(ShellController {
            app: app_handle,
            hub: self.hub.clone(),
            prefs: Mutex::new(self.prefs.clone()),
            surfaces: Mutex::new(BTreeMap::new()),
            struts: Mutex::new(None),
            strut_configured: AtomicBool::new(false),
            output_width: Mutex::new(None),
        });

        let strut_manager = {
            let ctrl = Arc::clone(&controller);
            ExclusiveZoneManager::start(move |width| {
                ctrl.strut_configured.store(true, Ordering::Release);
                {
                    let mut guard = ctrl
                        .output_width
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *guard = Some(width);
                }
                let snap = ctrl.hub.snapshot();
                ctrl.sync_all_surfaces(&snap);
            })
        };
        *controller
            .struts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(strut_manager);

        let dispatcher = {
            let ctrl = Arc::clone(&controller);
            ShellDispatcher::new(move |action| ctrl.execute_action(action))
        };

        let initial_snap = self.hub.snapshot();
        let monitor_w = monitor_logical_width(&initial_snap.hyprland);
        let initial_visible: BTreeSet<String> = self
            .components
            .iter()
            .filter_map(|c| {
                let spec = c.spec();
                spec.visible_on_start.then(|| spec.id.to_owned())
            })
            .collect();
        let socket_label = socket_path.file_name().map_or_else(
            || "runeshell.sock".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );

        let mut start_visible = Vec::new();
        for component in self.components {
            let spec = component.spec();
            let (size, options) = spec.overlay_options(monitor_w, &self.prefs);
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
                },
                dispatcher: dispatcher.clone(),
            };

            let handle = app.overlay(configured, host_state);
            let visible = Arc::new(AtomicBool::new(spec.visible_on_start));
            if spec.visible_on_start {
                start_visible.push((spec, handle.clone()));
            }
            controller
                .surfaces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    spec.id.to_owned(),
                    Arc::new(MountedSurface {
                        spec,
                        handle,
                        visible,
                        last_size: Mutex::new(size),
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
            "runeshell daemon ready"
        );

        let run_result = app.try_run();

        if let Some(mgr) = controller
            .struts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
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
