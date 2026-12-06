//! Wayland `wl_output` tracker and `zwlr_layer_shell_v1` per-output exclusive-zone strut manager.
//!
//! Rune rev `657ec3e` currently hardcodes `exclusive_zone = 0` for edge overlays
//! (`crates/rune/src/platform/layer_shell_machine.rs`). Until Rune exposes configurable layer-shell
//! exclusive zones upstream, this platform shim:
//! 1. Binds every `wl_output` global on the Wayland registry, tracking `Name`, `Geometry`, `Mode`,
//!    `Scale`, `Done`, and `GlobalRemove` in a live `BTreeMap<u32, OutputInfo>`.
//! 2. Maintains invisible, click-through (`empty wl_region`, `KeyboardInteractivity::None`)
//!    `Layer::Top` `zwlr_layer_surface_v1` struts bound to specific `wl_output`s across all four
//!    screen edges (`BarEdge::{Top, Bottom, Left, Right}`), plus global `set_hidden(bool)` support
//!    (`exclusive_zone = 0` for `bar-off`).
//! 3. Emits [`OutputChangeEvent`] notifications on output hotplug/resize so [`crate::ShellHost`]
//!    dynamically mounts, resizes, and unmounts per-monitor bars.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use calloop::EventLoop;
use calloop::channel::{self, Sender};
use calloop_wayland_source::WaylandSource;
use serde::Serialize;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};

use crate::surface::BarEdge;

/// Live Wayland output descriptor tracked from `wl_output` globals.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OutputInfo {
    /// Wayland registry global name (passed to `NativeDisplayId::Wayland(global_name)`).
    pub global_name: u32,
    /// Connector name reported by `wl_output::Event::Name` (e.g. `"DP-1"`, `"eDP-1"`).
    pub connector_name: String,
    /// Logical output width in Wayland points (accounting for scale and 90°/270° rotation).
    pub logical_width: f32,
    /// Logical output height in Wayland points (accounting for scale and 90°/270° rotation).
    pub logical_height: f32,
    /// Integer or effective output scale factor.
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
    /// A new `wl_output` completed its initial `Done` handshake.
    Added(OutputInfo),
    /// An existing `wl_output` changed mode, scale, rotation, or connector name.
    Updated(OutputInfo),
    /// A `wl_output` global was removed from the Wayland registry.
    Removed {
        global_name: u32,
        connector_name: String,
    },
    /// Compositor-delivered logical dimensions from a strut `zwlr_layer_surface_v1::Configure`.
    ConfigureSize {
        output_global_id: Option<u32>,
        edge: BarEdge,
        width: f32,
        height: f32,
    },
}

/// Computed `zwlr_layer_surface_v1` configuration parameters for a single edge strut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StrutLayerGeometry {
    pub anchor: Anchor,
    pub size: (u32, u32),
    pub exclusive_zone: i32,
}

/// Computes the Wayland `zwlr_layer_surface_v1` anchor bits, `(width, height)` request, and
/// `exclusive_zone` value for a strut on `edge`.
///
/// When `hidden` is `true` (e.g. `bar-off`), `exclusive_zone` is forced to `0` so tiled windows
/// immediately reclaim the edge space without destroying the strut surface.
#[must_use]
pub fn strut_layer_geometry(edge: BarEdge, zone_px: u32, hidden: bool) -> StrutLayerGeometry {
    let effective_zone = if hidden {
        0
    } else {
        i32::try_from(zone_px).unwrap_or(i32::MAX)
    };
    match edge {
        BarEdge::Top => StrutLayerGeometry {
            anchor: Anchor::Top | Anchor::Left | Anchor::Right,
            size: (0, zone_px.max(1)),
            exclusive_zone: effective_zone,
        },
        BarEdge::Bottom => StrutLayerGeometry {
            anchor: Anchor::Bottom | Anchor::Left | Anchor::Right,
            size: (0, zone_px.max(1)),
            exclusive_zone: effective_zone,
        },
        BarEdge::Left => StrutLayerGeometry {
            anchor: Anchor::Left | Anchor::Top | Anchor::Bottom,
            size: (zone_px.max(1), 0),
            exclusive_zone: effective_zone,
        },
        BarEdge::Right => StrutLayerGeometry {
            anchor: Anchor::Right | Anchor::Top | Anchor::Bottom,
            size: (zone_px.max(1), 0),
            exclusive_zone: effective_zone,
        },
    }
}

/// Computes logical `(width, height)` from a `wl_output` physical mode, integer scale factor, and
/// whether the output's transform rotates it by 90° or 270°.
#[must_use]
pub fn compute_output_logical_size(
    mode_width: i32,
    mode_height: i32,
    scale: i32,
    rotated_90_or_270: bool,
) -> (f32, f32) {
    let eff_scale = scale.max(1) as f32;
    let phys_w = mode_width.max(0) as f32;
    let phys_h = mode_height.max(0) as f32;
    let (w, h) = if rotated_90_or_270 {
        (phys_h / eff_scale, phys_w / eff_scale)
    } else {
        (phys_w / eff_scale, phys_h / eff_scale)
    };
    (w, h)
}

/// Returns `true` for 90° / 270° Wayland output transforms that swap width and height.
#[must_use]
pub const fn is_rotated_90_or_270(transform: wl_output::Transform) -> bool {
    matches!(
        transform,
        wl_output::Transform::_90
            | wl_output::Transform::_270
            | wl_output::Transform::Flipped90
            | wl_output::Transform::Flipped270
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StrutSpec {
    namespace: String,
    output_global_id: Option<u32>,
    edge: BarEdge,
    zone_px: u32,
}

enum Command {
    Set { id: String, spec: StrutSpec },
    Remove { id: String },
    SetHidden(bool),
    Shutdown,
}

type OutputCallback = Arc<dyn Fn(OutputChangeEvent) + Send + Sync>;

/// Thread-safe handle driving Wayland `wl_output` tracking and per-output `zwlr_layer_shell_v1`
/// exclusive-zone struts.
#[derive(Clone)]
pub struct ExclusiveZoneManager {
    tx: Option<Sender<Command>>,
    outputs: Arc<Mutex<BTreeMap<u32, OutputInfo>>>,
    hidden: Arc<AtomicBool>,
}

impl ExclusiveZoneManager {
    /// Creates a no-op manager without connecting to Wayland (useful for headless tests).
    #[must_use]
    pub fn noop() -> Self {
        Self {
            tx: None,
            outputs: Arc::new(Mutex::new(BTreeMap::new())),
            hidden: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Connects to the active Wayland display and starts the event-driven output & strut thread.
    ///
    /// Gracefully returns a no-op manager when no Wayland compositor or `zwlr_layer_shell_v1`
    /// global is available (e.g. headless tests).
    #[must_use]
    pub fn start(on_output_change: impl Fn(OutputChangeEvent) + Send + Sync + 'static) -> Self {
        let outputs = Arc::new(Mutex::new(BTreeMap::new()));
        let hidden = Arc::new(AtomicBool::new(false));
        let Ok(conn) = Connection::connect_to_env() else {
            tracing::debug!("exclusive-zone strut disabled: no Wayland display");
            return Self {
                tx: None,
                outputs,
                hidden,
            };
        };

        let (tx, rx) = channel::channel::<Command>();
        let callback: OutputCallback = Arc::new(on_output_change);
        let outputs_thread = Arc::clone(&outputs);

        let spawned = thread::Builder::new()
            .name("runeshell-layer-strut".to_owned())
            .spawn(move || {
                if let Err(err) = run_strut_loop(conn, rx, callback, outputs_thread) {
                    tracing::warn!(error = %err, "exclusive-zone strut loop stopped");
                }
            });

        match spawned {
            Ok(_) => Self {
                tx: Some(tx),
                outputs,
                hidden,
            },
            Err(err) => {
                tracing::warn!(error = %err, "failed to spawn exclusive-zone strut thread");
                Self {
                    tx: None,
                    outputs,
                    hidden,
                }
            }
        }
    }

    /// Returns a snapshot of all live Wayland outputs keyed by `wl_output` registry global name.
    #[must_use]
    pub fn outputs(&self) -> BTreeMap<u32, OutputInfo> {
        self.outputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns `true` if global strut hiding (`bar-off`) is currently active.
    #[must_use]
    pub fn is_hidden(&self) -> bool {
        self.hidden.load(Ordering::Acquire)
    }

    /// Globally hides or restores all exclusive-zone struts (`exclusive_zone = 0` when hidden).
    pub fn set_hidden(&self, hidden: bool) {
        self.hidden.store(hidden, Ordering::Release);
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::SetHidden(hidden));
        }
    }

    /// Reserves `zone_px` logical pixels along `edge` on the compositor's default output (`None`),
    /// or releases the reservation when `zone_px == 0`.
    pub fn set_zone(&self, id: &str, namespace: &str, edge: BarEdge, zone_px: u32) {
        self.set_output_zone(id, namespace, None, edge, zone_px);
    }

    /// Reserves `zone_px` logical pixels along `edge` on the specified `wl_output` global ID (or
    /// the compositor's default output when `output_global_id` is `None`), or removes the strut
    /// when `zone_px == 0`.
    pub fn set_output_zone(
        &self,
        id: &str,
        namespace: &str,
        output_global_id: Option<u32>,
        edge: BarEdge,
        zone_px: u32,
    ) {
        let Some(tx) = &self.tx else {
            return;
        };
        if zone_px == 0 {
            let _ = tx.send(Command::Remove { id: id.to_owned() });
        } else {
            let _ = tx.send(Command::Set {
                id: id.to_owned(),
                spec: StrutSpec {
                    namespace: format!("{namespace}-strut"),
                    output_global_id,
                    edge,
                    zone_px,
                },
            });
        }
    }

    /// Removes the strut identified by `id`.
    pub fn remove_zone(&self, id: &str) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Remove { id: id.to_owned() });
        }
    }

    /// Releases all reservations and shuts down the background Wayland thread.
    pub fn shutdown(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Shutdown);
        }
    }
}

struct TrackedOutput {
    global_name: u32,
    wl_output: WlOutput,
    connector_name: String,
    mode_width: i32,
    mode_height: i32,
    scale: i32,
    transform: wl_output::Transform,
    announced: bool,
    last_info: Option<OutputInfo>,
}

impl TrackedOutput {
    fn new(global_name: u32, wl_output: WlOutput) -> Self {
        Self {
            global_name,
            wl_output,
            connector_name: format!("wl-output-{global_name}"),
            mode_width: 0,
            mode_height: 0,
            scale: 1,
            transform: wl_output::Transform::Normal,
            announced: false,
            last_info: None,
        }
    }

    fn build_info(&self) -> OutputInfo {
        let rotated = is_rotated_90_or_270(self.transform);
        let (logical_width, logical_height) =
            compute_output_logical_size(self.mode_width, self.mode_height, self.scale, rotated);
        OutputInfo {
            global_name: self.global_name,
            connector_name: self.connector_name.clone(),
            logical_width,
            logical_height,
            scale: self.scale.max(1) as f32,
        }
    }

    fn release(self) {
        if self.wl_output.version() >= 3 {
            self.wl_output.release();
        }
    }
}

struct LiveStrut {
    spec: StrutSpec,
    surface: WlSurface,
    layer_surface: ZwlrLayerSurfaceV1,
    backing: Option<TransparentBuffer>,
    last_configured: Option<(u32, u32)>,
}

impl LiveStrut {
    fn destroy(self) {
        self.layer_surface.destroy();
        self.surface.destroy();
        if let Some(buf) = self.backing {
            buf.destroy();
        }
    }
}

struct TransparentBuffer {
    _file: File,
    pool: WlShmPool,
    buffer: WlBuffer,
    width: u32,
    height: u32,
}

impl TransparentBuffer {
    fn create(
        shm: &WlShm,
        qh: &QueueHandle<WaylandState>,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        let w = width.max(1);
        let h = height.max(1);
        let stride = w.checked_mul(4)?;
        let byte_len = stride.checked_mul(h)?;
        let size_i32 = i32::try_from(byte_len).ok()?;
        let w_i32 = i32::try_from(w).ok()?;
        let h_i32 = i32::try_from(h).ok()?;
        let stride_i32 = i32::try_from(stride).ok()?;

        // `tempfile::tempfile()` creates an unlinked anonymous file; `set_len` zero-fills it
        // (100% transparent ARGB8888 pixels) with zero `unsafe` code.
        let file = tempfile::tempfile().ok()?;
        file.set_len(u64::from(byte_len)).ok()?;

        let pool = shm.create_pool(file.as_fd(), size_i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            w_i32,
            h_i32,
            stride_i32,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        Some(Self {
            _file: file,
            pool,
            buffer,
            width: w,
            height: h,
        })
    }

    fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

struct WaylandState {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    layer_shell: Option<ZwlrLayerShellV1>,
    outputs: BTreeMap<u32, TrackedOutput>,
    shared_outputs: Arc<Mutex<BTreeMap<u32, OutputInfo>>>,
    struts: HashMap<String, LiveStrut>,
    hidden: bool,
    on_output_change: OutputCallback,
    should_exit: bool,
}

impl WaylandState {
    fn apply_set(&mut self, id: String, spec: StrutSpec, qh: &QueueHandle<Self>) {
        let (Some(compositor), Some(layer_shell)) = (&self.compositor, &self.layer_shell) else {
            tracing::debug!("skipping exclusive-zone strut: compositor lacks zwlr_layer_shell_v1");
            return;
        };

        if let Some(existing) = self.struts.get_mut(&id) {
            if existing.spec == spec {
                return;
            }
            if existing.spec.edge == spec.edge
                && existing.spec.namespace == spec.namespace
                && existing.spec.output_global_id == spec.output_global_id
            {
                apply_layer_config(&existing.layer_surface, &spec, self.hidden);
                apply_empty_input_region(compositor, &existing.surface, qh);
                existing.surface.commit();
                existing.spec = spec;
                return;
            }
        }

        if let Some(old) = self.struts.remove(&id) {
            old.destroy();
        }

        let target_output = spec
            .output_global_id
            .and_then(|gid| self.outputs.get(&gid).map(|o| &o.wl_output));
        if spec.output_global_id.is_some() && target_output.is_none() {
            tracing::debug!(
                strut_id = %id,
                output_global_id = ?spec.output_global_id,
                "deferring strut creation: target wl_output global not found"
            );
            return;
        }

        let surface = compositor.create_surface(qh, ());
        apply_empty_input_region(compositor, &surface, qh);

        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            target_output,
            Layer::Top,
            spec.namespace.clone(),
            qh,
            id.clone(),
        );
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        apply_layer_config(&layer_surface, &spec, self.hidden);
        surface.commit();

        self.struts.insert(
            id,
            LiveStrut {
                spec,
                surface,
                layer_surface,
                backing: None,
                last_configured: None,
            },
        );
    }

    fn apply_hidden(&mut self, hidden: bool, qh: &QueueHandle<Self>) {
        if self.hidden == hidden {
            return;
        }
        self.hidden = hidden;
        let Some(compositor) = &self.compositor else {
            return;
        };
        for strut in self.struts.values() {
            apply_layer_config(&strut.layer_surface, &strut.spec, hidden);
            apply_empty_input_region(compositor, &strut.surface, qh);
            strut.surface.commit();
        }
    }

    fn apply_remove(&mut self, id: &str) {
        if let Some(old) = self.struts.remove(id) {
            old.destroy();
        }
    }

    fn remove_struts_for_output(&mut self, global_name: u32) {
        let to_remove: Vec<String> = self
            .struts
            .iter()
            .filter(|(_, strut)| strut.spec.output_global_id == Some(global_name))
            .map(|(id, _)| id.clone())
            .collect();
        for id in to_remove {
            self.apply_remove(&id);
        }
    }

    fn destroy_all(&mut self) {
        let drained: Vec<LiveStrut> = self.struts.drain().map(|(_, s)| s).collect();
        for strut in drained {
            strut.destroy();
        }
        let outputs = std::mem::take(&mut self.outputs);
        for (_, out) in outputs {
            out.release();
        }
        self.shared_outputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

fn apply_layer_config(layer_surface: &ZwlrLayerSurfaceV1, spec: &StrutSpec, hidden: bool) {
    let geom = strut_layer_geometry(spec.edge, spec.zone_px, hidden);
    layer_surface.set_anchor(geom.anchor);
    layer_surface.set_margin(0, 0, 0, 0);
    layer_surface.set_size(geom.size.0, geom.size.1);
    layer_surface.set_exclusive_zone(geom.exclusive_zone);
}

fn apply_empty_input_region(
    compositor: &WlCompositor,
    surface: &WlSurface,
    qh: &QueueHandle<WaylandState>,
) {
    let region = compositor.create_region(qh, ());
    surface.set_input_region(Some(&region));
    region.destroy();
}

fn run_strut_loop(
    conn: Connection,
    rx: channel::Channel<Command>,
    on_output_change: OutputCallback,
    shared_outputs: Arc<Mutex<BTreeMap<u32, OutputInfo>>>,
) -> anyhow::Result<()> {
    let mut event_queue = conn.new_event_queue::<WaylandState>();
    let qh = event_queue.handle();

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    let mut state = WaylandState {
        compositor: None,
        shm: None,
        layer_shell: None,
        outputs: BTreeMap::new(),
        shared_outputs,
        struts: HashMap::new(),
        hidden: false,
        on_output_change,
        should_exit: false,
    };

    // Initial roundtrip binds globals (`wl_compositor`, `wl_shm`, `zwlr_layer_shell_v1`, and all
    // initial `wl_output` globals); a second roundtrip collects initial `wl_output::Event::Done`.
    event_queue.roundtrip(&mut state)?;
    event_queue.roundtrip(&mut state)?;

    if state.compositor.is_none() || state.shm.is_none() || state.layer_shell.is_none() {
        tracing::warn!(
            "Wayland compositor is missing wl_compositor, wl_shm, or zwlr_layer_shell_v1; bar space reservation disabled"
        );
        return Ok(());
    }

    let mut event_loop: EventLoop<WaylandState> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();
    let qh_cmd = qh.clone();

    loop_handle
        .insert_source(rx, move |event, _, state| match event {
            channel::Event::Msg(Command::Set { id, spec }) => {
                state.apply_set(id, spec, &qh_cmd);
            }
            channel::Event::Msg(Command::Remove { id }) => {
                state.apply_remove(&id);
            }
            channel::Event::Msg(Command::SetHidden(hidden)) => {
                state.apply_hidden(hidden, &qh_cmd);
            }
            channel::Event::Msg(Command::Shutdown) | channel::Event::Closed => {
                state.destroy_all();
                state.should_exit = true;
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to register strut command channel: {err}"))?;

    WaylandSource::new(conn.clone(), event_queue)
        .insert(loop_handle)
        .map_err(|err| anyhow::anyhow!("failed to register Wayland source: {err}"))?;

    while !state.should_exit {
        let _ = conn.flush();
        event_loop.dispatch(None, &mut state)?;
    }
    let _ = conn.flush();
    Ok(())
}

impl Dispatch<WlRegistry, ()> for WaylandState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(4), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "zwlr_layer_shell_v1" if state.layer_shell.is_none() => {
                    state.layer_shell =
                        Some(registry.bind::<ZwlrLayerShellV1, _, _>(name, version.min(4), qh, ()));
                }
                "wl_output" => {
                    let wl_output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                    state
                        .outputs
                        .insert(name, TrackedOutput::new(name, wl_output));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(removed) = state.outputs.remove(&name) {
                    let connector_name = removed.connector_name.clone();
                    state.remove_struts_for_output(name);
                    removed.release();
                    state
                        .shared_outputs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&name);
                    (state.on_output_change)(OutputChangeEvent::Removed {
                        global_name: name,
                        connector_name,
                    });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for WaylandState {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.outputs.get_mut(global_name) else {
            return;
        };

        match event {
            wl_output::Event::Name { name } => {
                if !name.is_empty() {
                    output.connector_name = name;
                }
            }
            wl_output::Event::Geometry {
                transform: WEnum::Value(t),
                ..
            } => {
                output.transform = t;
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } => {
                let is_current = match flags {
                    WEnum::Value(mode) => mode.contains(wl_output::Mode::Current),
                    WEnum::Unknown(_) => false,
                };
                if is_current || output.mode_width == 0 {
                    output.mode_width = width;
                    output.mode_height = height;
                }
            }
            wl_output::Event::Scale { factor } => {
                output.scale = factor.max(1);
            }
            wl_output::Event::Done => {
                let info = output.build_info();
                let was_announced = output.announced;
                let changed = output.last_info.as_ref() != Some(&info);
                output.announced = true;
                output.last_info = Some(info.clone());

                state
                    .shared_outputs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(*global_name, info.clone());

                if !was_announced {
                    (state.on_output_change)(OutputChangeEvent::Added(info));
                } else if changed {
                    (state.on_output_change)(OutputChangeEvent::Updated(info));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, String> for WaylandState {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        id: &String,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer_surface.ack_configure(serial);

                let Some(strut) = state.struts.get_mut(id) else {
                    return;
                };
                let (target_w, target_h) = if strut.spec.edge.is_vertical() {
                    (
                        if width > 0 {
                            width
                        } else {
                            strut.spec.zone_px.max(1)
                        },
                        if height > 0 { height } else { 1 },
                    )
                } else {
                    (
                        if width > 0 { width } else { 1 },
                        if height > 0 {
                            height
                        } else {
                            strut.spec.zone_px.max(1)
                        },
                    )
                };

                let needs_new_buffer = strut
                    .backing
                    .as_ref()
                    .is_none_or(|b| b.width != target_w || b.height != target_h);

                if needs_new_buffer
                    && let Some(shm) = &state.shm
                    && let Some(next_buf) = TransparentBuffer::create(shm, qh, target_w, target_h)
                    && let Some(old) = strut.backing.replace(next_buf)
                {
                    old.destroy();
                }

                if let Some(compositor) = &state.compositor {
                    apply_empty_input_region(compositor, &strut.surface, qh);
                }

                if let Some(buf) = &strut.backing {
                    strut.surface.attach(Some(&buf.buffer), 0, 0);
                    strut
                        .surface
                        .damage_buffer(0, 0, target_w as i32, target_h as i32);
                }
                strut.surface.commit();

                let dims = (target_w, target_h);
                if width > 0 && height > 0 && strut.last_configured != Some(dims) {
                    strut.last_configured = Some(dims);
                    let output_global_id = strut.spec.output_global_id;
                    let edge = strut.spec.edge;
                    (state.on_output_change)(OutputChangeEvent::ConfigureSize {
                        output_global_id,
                        edge,
                        width: width as f32,
                        height: height as f32,
                    });
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.apply_remove(id);
            }
            _ => {}
        }
    }
}

delegate_noop!(WaylandState: ignore WlCompositor);
delegate_noop!(WaylandState: ignore WlSurface);
delegate_noop!(WaylandState: ignore WlRegion);
delegate_noop!(WaylandState: ignore WlShm);
delegate_noop!(WaylandState: ignore WlShmPool);
delegate_noop!(WaylandState: ignore WlBuffer);
delegate_noop!(WaylandState: ignore ZwlrLayerShellV1);
