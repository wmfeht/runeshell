//! Wayland `zwlr_layer_shell_v1` exclusive-zone strut manager.
//!
//! Rune rev `657ec3e` currently hardcodes `exclusive_zone = 0` for edge overlays
//! (`crates/rune/src/platform/layer_shell_machine.rs`). Until Rune exposes configurable layer-shell
//! exclusive zones upstream, this thin platform shim reserves the exact bar height via an
//! invisible, click-through (`empty wl_region`, `KeyboardInteractivity::None`) `Layer::Top`
//! `zwlr_layer_surface_v1` anchored across the target screen edge (`Top|Left|Right` or
//! `Bottom|Left|Right`).
//!
//! Because the strut stretches across the output (`width = 0` with `Left | Right` anchors), the
//! compositor also delivers exact logical output widths in `zwlr_layer_surface_v1::Event::Configure`,
//! which are forwarded back so edge bars stay flush when outputs resize.

use std::collections::HashMap;
use std::fs::File;
use std::os::fd::AsFd;
use std::sync::Arc;
use std::thread;

use calloop::EventLoop;
use calloop::channel::{self, Sender};
use calloop_wayland_source::WaylandSource;
use rune::ScreenEdge;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct StrutSpec {
    namespace: String,
    edge: ScreenEdge,
    zone_px: u32,
}

enum Command {
    Set { id: String, spec: StrutSpec },
    Remove { id: String },
    Shutdown,
}

type WidthCallback = Arc<dyn Fn(f32) + Send + Sync>;

/// Thread-safe handle driving Wayland `zwlr_layer_shell_v1` exclusive-zone struts.
#[derive(Clone)]
pub struct ExclusiveZoneManager {
    tx: Option<Sender<Command>>,
}

impl ExclusiveZoneManager {
    /// Connects to the active Wayland display and starts the event-driven strut thread.
    ///
    /// Gracefully returns a no-op manager when no Wayland compositor or `zwlr_layer_shell_v1`
    /// global is available (e.g. headless tests).
    #[must_use]
    pub fn start(on_output_width: impl Fn(f32) + Send + Sync + 'static) -> Self {
        let Ok(conn) = Connection::connect_to_env() else {
            tracing::debug!("exclusive-zone strut disabled: no Wayland display");
            return Self { tx: None };
        };

        let (tx, rx) = channel::channel::<Command>();
        let callback: WidthCallback = Arc::new(on_output_width);

        let spawned = thread::Builder::new()
            .name("runeshell-layer-strut".to_owned())
            .spawn(move || {
                if let Err(err) = run_strut_loop(conn, rx, callback) {
                    tracing::warn!(error = %err, "exclusive-zone strut loop stopped");
                }
            });

        match spawned {
            Ok(_) => Self { tx: Some(tx) },
            Err(err) => {
                tracing::warn!(error = %err, "failed to spawn exclusive-zone strut thread");
                Self { tx: None }
            }
        }
    }

    /// Reserves `zone_px` logical pixels along `edge` for surface `id`, or releases the
    /// reservation when `zone_px == 0`.
    pub fn set_zone(&self, id: &str, namespace: &str, edge: ScreenEdge, zone_px: u32) {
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
                    edge,
                    zone_px,
                },
            });
        }
    }

    /// Releases all reservations and shuts down the background Wayland thread.
    pub fn shutdown(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Shutdown);
        }
    }
}

struct LiveStrut {
    spec: StrutSpec,
    surface: WlSurface,
    layer_surface: ZwlrLayerSurfaceV1,
    backing: Option<TransparentBuffer>,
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
    struts: HashMap<String, LiveStrut>,
    on_output_width: WidthCallback,
    last_reported_width: Option<u32>,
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
            if existing.spec.edge == spec.edge && existing.spec.namespace == spec.namespace {
                apply_layer_config(&existing.layer_surface, &spec);
                apply_empty_input_region(compositor, &existing.surface, qh);
                existing.surface.commit();
                existing.spec = spec;
                return;
            }
        }

        if let Some(old) = self.struts.remove(&id) {
            old.destroy();
        }

        let surface = compositor.create_surface(qh, ());
        apply_empty_input_region(compositor, &surface, qh);

        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            None,
            Layer::Top,
            spec.namespace.clone(),
            qh,
            id.clone(),
        );
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        apply_layer_config(&layer_surface, &spec);
        surface.commit();

        self.struts.insert(
            id,
            LiveStrut {
                spec,
                surface,
                layer_surface,
                backing: None,
            },
        );
    }

    fn apply_remove(&mut self, id: &str) {
        if let Some(old) = self.struts.remove(id) {
            old.destroy();
        }
    }

    fn destroy_all(&mut self) {
        let drained: Vec<LiveStrut> = self.struts.drain().map(|(_, s)| s).collect();
        for strut in drained {
            strut.destroy();
        }
    }
}

fn apply_layer_config(layer_surface: &ZwlrLayerSurfaceV1, spec: &StrutSpec) {
    let anchor = match spec.edge {
        ScreenEdge::Top => Anchor::Top | Anchor::Left | Anchor::Right,
        ScreenEdge::Bottom => Anchor::Bottom | Anchor::Left | Anchor::Right,
    };
    layer_surface.set_anchor(anchor);
    layer_surface.set_margin(0, 0, 0, 0);
    // width = 0 with Left|Right anchored instructs the compositor to span the full output width.
    layer_surface.set_size(0, spec.zone_px);
    layer_surface.set_exclusive_zone(i32::try_from(spec.zone_px).unwrap_or(i32::MAX));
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
    on_output_width: WidthCallback,
) -> anyhow::Result<()> {
    let mut event_queue = conn.new_event_queue::<WaylandState>();
    let qh = event_queue.handle();

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    let mut state = WaylandState {
        compositor: None,
        shm: None,
        layer_shell: None,
        struts: HashMap::new(),
        on_output_width,
        last_reported_width: None,
        should_exit: false,
    };

    // Initial roundtrip to bind wl_compositor, wl_shm, and zwlr_layer_shell_v1.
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
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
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
                _ => {}
            }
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
                let target_w = if width > 0 { width } else { 1 };
                let target_h = if height > 0 {
                    height
                } else {
                    strut.spec.zone_px.max(1)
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

                if width > 0 && state.last_reported_width != Some(width) {
                    state.last_reported_width = Some(width);
                    (state.on_output_width)(width as f32);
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
