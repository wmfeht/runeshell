//! System Tray service hosting `org.kde.StatusNotifierWatcher`, querying
//! `org.kde.StatusNotifierItem` properties/pixmaps, and bridging `com.canonical.dbusmenu`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;

pub const SNW_BUS_NAME: &str = "org.kde.StatusNotifierWatcher";
pub const SNW_OBJECT_PATH: &str = "/StatusNotifierWatcher";
pub const SNI_INTERFACE: &str = "org.kde.StatusNotifierItem";
pub const SNI_DEFAULT_PATH: &str = "/StatusNotifierItem";
pub const DBUSMENU_INTERFACE: &str = "com.canonical.dbusmenu";

/// Canonical `StatusNotifierItem.Status` visibility state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrayStatus {
    Passive,
    #[default]
    Active,
    NeedsAttention,
}

impl TrayStatus {
    /// Parses a StatusNotifierItem `Status` string (`"Passive"`, `"Active"`, `"NeedsAttention"`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "passive" => Self::Passive,
            "needsattention" | "needs-attention" | "needs_attention" => Self::NeedsAttention,
            _ => Self::Active,
        }
    }
}

/// Metadata extracted from a StatusNotifierItem ARGB32 `IconPixmap` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayPixmapMeta {
    pub width: i32,
    pub height: i32,
    pub byte_len: usize,
    pub has_pixels: bool,
}

/// Recursive menu entry parsed from `com.canonical.dbusmenu.GetLayout`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayMenuItem {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_state: Option<i32>,
    pub is_separator: bool,
    #[serde(default)]
    pub children: Vec<TrayMenuItem>,
}

/// Serializable state for a single StatusNotifierItem in the tray.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayItem {
    /// Unique watcher registration key (`<bus_name><object_path>`).
    pub service_key: String,
    /// D-Bus bus name owning this SNI object.
    pub bus_name: String,
    /// D-Bus object path (typically `/StatusNotifierItem`).
    pub object_path: String,
    /// Application-reported `Id` property (e.g. `"hokum"`, `"steam"`).
    pub id: String,
    /// Human-readable title (`Title` property).
    pub title: String,
    /// Visibility status (`Passive`, `Active`, `NeedsAttention`).
    pub status: TrayStatus,
    /// Optional freedesktop icon name (`IconName` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    /// Optional app-supplied icon theme root (`IconThemePath` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_theme_path: Option<String>,
    /// Resolved on-disk icon path when found via XDG icon lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    /// `true` when the icon follows the freedesktop `*-symbolic` naming convention and should be
    /// tinted with the active bar foreground color.
    pub is_symbolic: bool,
    /// Best ARGB32 pixmap metadata when `IconPixmap` is populated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixmap: Option<TrayPixmapMeta>,
    /// Tooltip title (`ToolTip.2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_title: Option<String>,
    /// Tooltip body (`ToolTip.3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_description: Option<String>,
    /// Whether primary click should open the menu instead of `Activate` (`ItemIsMenu`).
    pub item_is_menu: bool,
    /// Optional `com.canonical.dbusmenu` object path (`Menu` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_path: Option<String>,
}

impl TrayItem {
    /// Best tooltip label for bar hover display (`tooltip_title || title || id`).
    #[must_use]
    pub fn display_tooltip(&self) -> &str {
        if let Some(tip) = self.tooltip_title.as_deref()
            && !tip.trim().is_empty()
        {
            return tip;
        }
        if !self.title.trim().is_empty() {
            return &self.title;
        }
        &self.id
    }
}

/// Snapshot of all registered tray items exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraySnapshot {
    pub available: bool,
    pub watcher_hosted: bool,
    pub items: Vec<TrayItem>,
}

impl TraySnapshot {
    /// Serializes this snapshot to a JSON value.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Serializes just the tray items array to a JSON value.
    #[must_use]
    pub fn items_json(&self) -> serde_json::Value {
        serde_json::to_value(&self.items).unwrap_or(serde_json::Value::Array(Vec::new()))
    }
}

/// Detects whether an icon name or filename follows the freedesktop `*-symbolic` convention.
#[must_use]
pub fn is_symbolic_icon(name_or_path: &str) -> bool {
    let trimmed = name_or_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let stem = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed);
    let without_ext = stem
        .strip_suffix(".svg")
        .or_else(|| stem.strip_suffix(".png"))
        .or_else(|| stem.strip_suffix(".symbolic.png"))
        .unwrap_or(stem);
    stem.ends_with(".symbolic.png")
        || without_ext.ends_with("-symbolic")
        || without_ext.ends_with("-symbolic-rtl")
        || without_ext.ends_with("-symbolic-ltr")
}

/// Returns `true` for tray app IDs owned natively by Omarchy bar widgets (filtered out of the
/// generic tray by default to avoid duplicates).
#[must_use]
pub fn is_omarchy_owned(id: &str) -> bool {
    matches!(
        id.trim().to_ascii_lowercase().as_str(),
        "localsend" | "nm-applet" | "blueman" | "blueman-tray"
    )
}

/// Filters tray items according to SNI visibility (`Passive` hidden) and optional Omarchy-owned
/// duplicate suppression.
#[must_use]
pub fn filter_visible_items(items: &[TrayItem], exclude_omarchy_owned: bool) -> Vec<TrayItem> {
    items
        .iter()
        .filter(|item| item.status != TrayStatus::Passive)
        .filter(|item| !exclude_omarchy_owned || !is_omarchy_owned(&item.id))
        .cloned()
        .collect()
}

/// Splits an SNI registration entry (`"org.foo.Bar/StatusNotifierItem"`, `":1.42/org/..."`, or
/// `"org.foo.Bar"`) into `(bus_name, object_path)`.
#[must_use]
pub fn parse_sni_service_key(service: &str, sender: Option<&str>) -> Option<(String, String)> {
    let trimmed = service.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') {
        let bus = sender?.trim();
        if bus.is_empty() {
            return None;
        }
        return Some((bus.to_owned(), trimmed.to_owned()));
    }
    if let Some((bus, rest)) = trimmed.split_once('/') {
        if bus.is_empty() {
            return None;
        }
        return Some((bus.to_owned(), format!("/{rest}")));
    }
    Some((trimmed.to_owned(), SNI_DEFAULT_PATH.to_owned()))
}

/// Formats a canonical watcher registration key `<bus_name><object_path>`.
#[must_use]
pub fn format_sni_service_key(bus_name: &str, object_path: &str) -> String {
    let path = if object_path.starts_with('/') {
        object_path
    } else {
        SNI_DEFAULT_PATH
    };
    format!("{bus_name}{path}")
}

/// Selects the best ARGB32 pixmap from `IconPixmap`, preferring the smallest valid icon `>= 24px`
/// or otherwise the largest available positive-dimension pixmap.
#[must_use]
pub fn select_best_pixmap(pixmaps: &[(i32, i32, Vec<u8>)]) -> Option<TrayPixmapMeta> {
    let best = pixmaps
        .iter()
        .filter(|(w, h, data)| *w > 0 && *h > 0 && !data.is_empty())
        .min_by_key(|(w, h, _)| {
            let max_dim = (*w).max(*h);
            if max_dim >= 24 {
                (0u8, max_dim - 24)
            } else {
                (1u8, 24 - max_dim)
            }
        })?;
    let expected = usize::try_from(best.0)
        .ok()
        .and_then(|w| usize::try_from(best.1).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|px| px.checked_mul(4));
    let has_pixels = expected.is_some_and(|need| best.2.len() >= need);
    Some(TrayPixmapMeta {
        width: best.0,
        height: best.1,
        byte_len: best.2.len(),
        has_pixels,
    })
}

/// Converts network-byte-order ARGB32 (as transmitted by SNI `IconPixmap`) to RGBA8888.
#[must_use]
pub fn argb32_to_rgba8888(argb: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(argb.len());
    for &[a, r, g, b] in argb.as_chunks::<4>().0 {
        rgba.push(r);
        rgba.push(g);
        rgba.push(b);
        rgba.push(a);
    }
    rgba
}

/// Default XDG icon theme search directories on Linux.
#[must_use]
pub fn default_xdg_icon_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME")
        && !xdg_data.trim().is_empty()
    {
        dirs.push(PathBuf::from(xdg_data).join("icons"));
    } else if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        dirs.push(PathBuf::from(&home).join(".local/share/icons"));
        dirs.push(PathBuf::from(home).join(".icons"));
    }
    dirs.push(PathBuf::from("/usr/share/icons"));
    dirs.push(PathBuf::from("/usr/share/pixmaps"));
    dirs
}

/// Resolves an SNI `icon_name` against `icon_theme_path` and standard XDG icon search roots.
#[must_use]
pub fn resolve_xdg_icon(
    icon_name: &str,
    icon_theme_path: Option<&str>,
    extra_roots: &[PathBuf],
) -> Option<PathBuf> {
    let trimmed = icon_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let direct = Path::new(trimmed);
    if direct.is_absolute() && direct.is_file() {
        return Some(direct.to_path_buf());
    }

    let mut roots = Vec::new();
    if let Some(theme_path) = icon_theme_path
        && !theme_path.trim().is_empty()
    {
        roots.push(PathBuf::from(theme_path.trim()));
    }
    roots.extend(extra_roots.iter().cloned());

    let extensions = ["svg", "png", "xpm"];
    let size_subdirs = [
        "scalable/apps",
        "scalable/status",
        "scalable/panel",
        "24x24/status",
        "24x24/apps",
        "22x22/status",
        "22x22/apps",
        "32x32/apps",
        "48x48/apps",
        "64x64/apps",
        "128x128/apps",
        "hicolor/scalable/apps",
        "hicolor/scalable/status",
        "hicolor/24x24/apps",
        "hicolor/24x24/status",
        "hicolor/32x32/apps",
        "hicolor/48x48/apps",
        "Adwaita/scalable/status",
        "Adwaita/scalable/apps",
    ];

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        // Direct file inside root
        for ext in extensions {
            let candidate = root.join(format!("{trimmed}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let exact = root.join(trimmed);
        if exact.is_file() {
            return Some(exact);
        }
        for sub in size_subdirs {
            for ext in extensions {
                let candidate = root.join(sub).join(format!("{trimmed}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Raw `com.canonical.dbusmenu` layout node `(id, properties, children)`.
pub type RawDbusMenuNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// Parses a `com.canonical.dbusmenu` recursive layout tuple into [`TrayMenuItem`].
#[must_use]
pub fn parse_dbusmenu_node(raw: &RawDbusMenuNode) -> TrayMenuItem {
    let (id, props, raw_children) = raw;
    let label = prop_string(props, "label").unwrap_or_default();
    let enabled = prop_bool(props, "enabled").unwrap_or(true);
    let visible = prop_bool(props, "visible").unwrap_or(true);
    let icon_name = prop_string(props, "icon-name").filter(|s| !s.is_empty());
    let toggle_type = prop_string(props, "toggle-type").filter(|s| !s.is_empty());
    let toggle_state = prop_i32(props, "toggle-state");
    let is_separator = prop_string(props, "type")
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("separator"));

    let mut children = Vec::with_capacity(raw_children.len());
    for child_val in raw_children {
        if let Ok(child_node) = RawDbusMenuNode::try_from(child_val.clone()) {
            children.push(parse_dbusmenu_node(&child_node));
        }
    }

    TrayMenuItem {
        id: *id,
        label,
        enabled,
        visible,
        icon_name,
        toggle_type,
        toggle_state,
        is_separator,
        children,
    }
}

fn prop_string(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = props.get(key)?;
    String::try_from(val.clone()).ok()
}

fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    let val = props.get(key)?;
    bool::try_from(val).ok()
}

fn prop_i32(props: &HashMap<String, OwnedValue>, key: &str) -> Option<i32> {
    let val = props.get(key)?;
    i32::try_from(val).ok()
}

/// Shared state for our in-process `org.kde.StatusNotifierWatcher` D-Bus object.
#[derive(Default)]
struct WatcherRegistry {
    /// Registered SNI keys (`<bus_name><object_path>`).
    items: BTreeMap<String, (String, String)>,
    /// Registered `StatusNotifierHost` bus names.
    hosts: Vec<String>,
}

struct StatusNotifierWatcherObj {
    registry: Arc<RwLock<WatcherRegistry>>,
    changed_tx: tokio::sync::mpsc::UnboundedSender<()>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl StatusNotifierWatcherObj {
    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.as_str());
        let Some((bus_name, object_path)) = parse_sni_service_key(service, sender) else {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid StatusNotifierItem service identifier: {service}"
            )));
        };
        let key = format_sni_service_key(&bus_name, &object_path);
        let inserted = {
            let mut guard = self
                .registry
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .items
                .insert(key.clone(), (bus_name, object_path))
                .is_none()
        };
        if inserted {
            let _ = Self::status_notifier_item_registered(&emitter, &key).await;
        }
        // Always trigger a refresh even on re-registration so updated icons/properties are picked up.
        let _ = self.changed_tx.send(());
        Ok(())
    }

    async fn register_status_notifier_host(
        &self,
        service: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let trimmed = service.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let added = {
            let mut guard = self
                .registry
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.hosts.iter().any(|h| h == trimmed) {
                guard.hosts.push(trimmed.to_owned());
                true
            } else {
                false
            }
        };
        if added {
            let _ = Self::status_notifier_host_registered(&emitter).await;
        }
        Ok(())
    }

    #[zbus(property)]
    async fn registered_status_notifier_items(&self) -> Vec<String> {
        self.registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .keys()
            .cloned()
            .collect()
    }

    #[zbus(property)]
    async fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct TrayServiceInner {
    snapshot: RwLock<TraySnapshot>,
    connection: AsyncMutex<Option<Connection>>,
    icon_dirs: Vec<PathBuf>,
}

/// Reactive System Tray service managing `StatusNotifierWatcher`, SNI items, and DBusMenu trees.
#[derive(Clone)]
pub struct TrayService {
    inner: Arc<TrayServiceInner>,
}

impl TrayService {
    /// Creates a new offline/initial [`TrayService`] without touching D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(TrayServiceInner {
                snapshot: RwLock::new(TraySnapshot::default()),
                connection: AsyncMutex::new(None),
                icon_dirs: default_xdg_icon_dirs(),
            }),
        }
    }

    /// Returns a cloned snapshot of the current tray state.
    #[must_use]
    pub fn snapshot(&self) -> TraySnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot (useful for deterministic headless tests or mock injection).
    pub fn set_snapshot(&self, snapshot: TraySnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Starts the async session D-Bus watcher (`org.kde.StatusNotifierWatcher` host or client
    /// fallback) on `rt`. Never blocks the caller.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(TraySnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; tray service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            let registry = Arc::new(RwLock::new(WatcherRegistry::default()));
            let (changed_tx, mut changed_rx) = tokio::sync::mpsc::unbounded_channel();

            // Attempt to host org.kde.StatusNotifierWatcher; if another watcher already owns the
            // well-known name, fall back to acting as a StatusNotifierHost client.
            let watcher_hosted = match conn
                .object_server()
                .at(
                    SNW_OBJECT_PATH,
                    StatusNotifierWatcherObj {
                        registry: Arc::clone(&registry),
                        changed_tx: changed_tx.clone(),
                    },
                )
                .await
            {
                Ok(_) => match conn.request_name(SNW_BUS_NAME).await {
                    Ok(_) => true,
                    Err(err) => {
                        tracing::debug!(
                            error = %err,
                            "another StatusNotifierWatcher already owns the name; using client mode"
                        );
                        false
                    }
                },
                Err(err) => {
                    tracing::warn!(error = %err, "failed to export StatusNotifierWatcher object");
                    false
                }
            };

            if !watcher_hosted
                && let Ok(snw_proxy) =
                    Proxy::new(&conn, SNW_BUS_NAME, SNW_OBJECT_PATH, SNW_BUS_NAME).await
            {
                let host_name = format!("org.kde.StatusNotifierHost-runeshell-{}", std::process::id());
                let _ = snw_proxy
                    .call_method("RegisterStatusNotifierHost", &(host_name.as_str(),))
                    .await;
                if let Ok(existing) = snw_proxy
                    .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
                    .await
                {
                    let mut guard = registry
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for raw in existing {
                        if let Some((bus, path)) = parse_sni_service_key(&raw, None) {
                            let key = format_sni_service_key(&bus, &path);
                            guard.items.insert(key, (bus, path));
                        }
                    }
                }
            }

            // Initial refresh so subscribers know tray service is live.
            service
                .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                .await;

            // Subscribe to NameOwnerChanged for automatic cleanup when tray apps exit.
            let dbus_proxy = DBusProxy::new(&conn).await.ok();
            let mut owner_stream = match &dbus_proxy {
                Some(p) => p.receive_name_owner_changed().await.ok(),
                None => None,
            };

            // Subscribe to org.kde.StatusNotifierItem live update signals (NewIcon, NewStatus, etc.).
            let mut sni_signal_stream = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(SNI_INTERFACE)
            {
                Ok(builder) => MessageStream::for_match_rule(builder.build(), &conn, Some(64))
                    .await
                    .ok(),
                Err(_) => None,
            };

            // If in client mode, also subscribe to watcher ItemRegistered/Unregistered signals.
            let snw_proxy = if !watcher_hosted {
                Proxy::new(&conn, SNW_BUS_NAME, SNW_OBJECT_PATH, SNW_BUS_NAME)
                    .await
                    .ok()
            } else {
                None
            };
            let mut reg_stream = match &snw_proxy {
                Some(p) => p.receive_signal("StatusNotifierItemRegistered").await.ok(),
                None => None,
            };
            let mut unreg_stream = match &snw_proxy {
                Some(p) => p
                    .receive_signal("StatusNotifierItemUnregistered")
                    .await
                    .ok(),
                None => None,
            };

            let mut changed_rx_open = true;

            while running.load(Ordering::Acquire) {
                let any_bus_stream = owner_stream.is_some()
                    || sni_signal_stream.is_some()
                    || reg_stream.is_some()
                    || unreg_stream.is_some();
                if !any_bus_stream && !changed_rx_open {
                    tracing::debug!("all tray D-Bus streams closed; exiting tray watcher");
                    break;
                }

                tokio::select! {
                    recv_opt = async {
                        if changed_rx_open {
                            changed_rx.recv().await
                        } else {
                            std::future::pending().await
                        }
                    } => {
                        match recv_opt {
                            Some(()) => {
                                service
                                    .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                    .await;
                            }
                            None => {
                                changed_rx_open = false;
                            }
                        }
                    }
                    sig_opt = async {
                        match owner_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(sig) => {
                                if let Ok(args) = sig.args() {
                                    let gone = args.new_owner().as_ref().is_none_or(|o| o.is_empty());
                                    if gone {
                                        let dead_name = args.name().as_str();
                                        let removed_keys = remove_items_for_bus(&registry, dead_name);
                                        if !removed_keys.is_empty() {
                                            if watcher_hosted
                                                && let Ok(iface_ref) = conn
                                                    .object_server()
                                                    .interface::<_, StatusNotifierWatcherObj>(SNW_OBJECT_PATH)
                                                    .await
                                            {
                                                let emitter = iface_ref.signal_emitter();
                                                for key in &removed_keys {
                                                    let _ = StatusNotifierWatcherObj::status_notifier_item_unregistered(
                                                        emitter,
                                                        key,
                                                    )
                                                    .await;
                                                }
                                            }
                                            service
                                                .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                                .await;
                                        }
                                    }
                                }
                            }
                            None => {
                                tracing::debug!("tray NameOwnerChanged stream closed");
                                owner_stream = None;
                            }
                        }
                    }
                    sni_opt = async {
                        match sni_signal_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sni_opt {
                            Some(Ok(msg)) => {
                                let is_sni_change = msg.header().member().is_some_and(|m| {
                                    matches!(
                                        m.as_str(),
                                        "NewIcon"
                                            | "NewOverlayIcon"
                                            | "NewAttentionIcon"
                                            | "NewStatus"
                                            | "NewTitle"
                                            | "NewToolTip"
                                    )
                                });
                                if is_sni_change {
                                    service
                                        .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                        .await;
                                }
                            }
                            Some(Err(err)) => {
                                tracing::debug!(error = %err, "tray SNI signal stream error");
                            }
                            None => {
                                tracing::debug!("tray SNI signal stream closed");
                                sni_signal_stream = None;
                            }
                        }
                    }
                    reg_opt = async {
                        match reg_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match reg_opt {
                            Some(msg) => {
                                if let Ok(raw) = msg.body().deserialize::<String>()
                                    && let Some((bus, path)) = parse_sni_service_key(&raw, None)
                                {
                                    let key = format_sni_service_key(&bus, &path);
                                    registry
                                        .write()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .items
                                        .insert(key, (bus, path));
                                    service
                                        .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                        .await;
                                }
                            }
                            None => {
                                tracing::debug!("tray ItemRegistered stream closed");
                                reg_stream = None;
                            }
                        }
                    }
                    unreg_opt = async {
                        match unreg_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match unreg_opt {
                            Some(msg) => {
                                if let Ok(raw) = msg.body().deserialize::<String>() {
                                    {
                                        let mut guard = registry
                                            .write()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        guard.items.remove(&raw);
                                        if let Some((bus, path)) = parse_sni_service_key(&raw, None) {
                                            guard.items.remove(&format_sni_service_key(&bus, &path));
                                        }
                                    }
                                    service
                                        .refresh_from_registry(&conn, &registry, watcher_hosted, &on_change)
                                        .await;
                                }
                            }
                            None => {
                                tracing::debug!("tray ItemUnregistered stream closed");
                                unreg_stream = None;
                            }
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
        })
    }

    async fn refresh_from_registry(
        &self,
        conn: &Connection,
        registry: &Arc<RwLock<WatcherRegistry>>,
        watcher_hosted: bool,
        on_change: &Arc<impl Fn(TraySnapshot) + Send + Sync + 'static>,
    ) {
        let entries: Vec<(String, String, String)> = registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .iter()
            .map(|(k, (b, p))| (k.clone(), b.clone(), p.clone()))
            .collect();

        let mut items = Vec::with_capacity(entries.len());
        for (service_key, bus_name, object_path) in entries {
            if let Some(item) = self
                .fetch_sni_item(conn, &service_key, &bus_name, &object_path)
                .await
            {
                items.push(item);
            }
        }
        items.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| a.service_key.cmp(&b.service_key))
        });

        let next = TraySnapshot {
            available: true,
            watcher_hosted,
            items,
        };
        let changed = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != next {
                *guard = next.clone();
                true
            } else {
                false
            }
        };
        if changed {
            on_change(next);
        }
    }

    async fn fetch_sni_item(
        &self,
        conn: &Connection,
        service_key: &str,
        bus_name: &str,
        object_path: &str,
    ) -> Option<TrayItem> {
        let props_proxy = PropertiesProxy::builder(conn)
            .destination(bus_name.to_owned())
            .ok()?
            .path(object_path.to_owned())
            .ok()?
            .build()
            .await
            .ok()?;

        let iface = zbus::names::InterfaceName::try_from(SNI_INTERFACE).ok()?;
        let all = props_proxy.get_all(iface).await.ok()?;

        let id = prop_string(&all, "Id").unwrap_or_else(|| service_key.to_owned());
        let title = prop_string(&all, "Title").unwrap_or_else(|| id.clone());
        let status = prop_string(&all, "Status")
            .map(|s| TrayStatus::parse(&s))
            .unwrap_or(TrayStatus::Active);
        let icon_name = prop_string(&all, "IconName").filter(|s| !s.is_empty());
        let icon_theme_path = prop_string(&all, "IconThemePath").filter(|s| !s.is_empty());
        let icon_path = icon_name.as_deref().and_then(|name| {
            resolve_xdg_icon(name, icon_theme_path.as_deref(), &self.inner.icon_dirs)
                .map(|p| p.to_string_lossy().into_owned())
        });
        let is_symbolic = icon_name.as_deref().is_some_and(is_symbolic_icon)
            || icon_path.as_deref().is_some_and(is_symbolic_icon);

        let pixmap = all
            .get("IconPixmap")
            .and_then(|v| Vec::<(i32, i32, Vec<u8>)>::try_from(v.clone()).ok())
            .and_then(|list| select_best_pixmap(&list));

        let (tooltip_title, tooltip_description) = all
            .get("ToolTip")
            .and_then(|v| {
                <(String, Vec<(i32, i32, Vec<u8>)>, String, String)>::try_from(v.clone()).ok()
            })
            .map_or((None, None), |(_, _, t, d)| {
                (
                    (!t.trim().is_empty()).then_some(t),
                    (!d.trim().is_empty()).then_some(d),
                )
            });

        let item_is_menu = prop_bool(&all, "ItemIsMenu").unwrap_or(false);
        let menu_path = all
            .get("Menu")
            .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
            .map(|p| p.to_string())
            .filter(|p| !p.is_empty() && p != "/");

        Some(TrayItem {
            service_key: service_key.to_owned(),
            bus_name: bus_name.to_owned(),
            object_path: object_path.to_owned(),
            id,
            title,
            status,
            icon_name,
            icon_theme_path,
            icon_path,
            is_symbolic,
            pixmap,
            tooltip_title,
            tooltip_description,
            item_is_menu,
            menu_path,
        })
    }

    fn find_item(&self, id_or_key: &str) -> Result<TrayItem, ServiceError> {
        let snap = self.snapshot();
        snap.items
            .into_iter()
            .find(|item| item.service_key == id_or_key || item.id == id_or_key)
            .ok_or_else(|| ServiceError::Dbus(format!("tray item not found: {id_or_key}")))
    }

    async fn connection(&self) -> Result<Connection, ServiceError> {
        self.inner
            .connection
            .lock()
            .await
            .clone()
            .ok_or_else(|| ServiceError::Dbus("tray D-Bus session is not connected".to_owned()))
    }

    /// Invokes `org.kde.StatusNotifierItem.Activate(x, y)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("Activate", &(x, y))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Invokes `org.kde.StatusNotifierItem.SecondaryActivate(x, y)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn secondary_activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("SecondaryActivate", &(x, y))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Invokes `org.kde.StatusNotifierItem.Scroll(delta, orientation)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn scroll(
        &self,
        id: &str,
        delta: i32,
        orientation: &str,
    ) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let orient = if orientation.eq_ignore_ascii_case("horizontal") {
            "horizontal"
        } else {
            "vertical"
        };
        proxy
            .call_method("Scroll", &(delta, orient))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Invokes `org.kde.StatusNotifierItem.ContextMenu(x, y)` (fallback for non-DBusMenu items).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn context_menu_fallback(
        &self,
        id: &str,
        x: i32,
        y: i32,
    ) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("ContextMenu", &(x, y))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Fetches the recursive `com.canonical.dbusmenu` layout tree for `id`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item has no menu path or the D-Bus call fails.
    pub async fn open_dbusmenu(&self, id: &str) -> Result<TrayMenuItem, ServiceError> {
        let item = self.find_item(id)?;
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, menu_path, DBUSMENU_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let _ = proxy.call_method("AboutToShow", &(0i32,)).await;
        let reply = proxy
            .call_method("GetLayout", &(0i32, -1i32, Vec::<String>::new()))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let (_revision, root): (u32, RawDbusMenuNode) = reply
            .body()
            .deserialize()
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(parse_dbusmenu_node(&root))
    }

    /// Fires `com.canonical.dbusmenu.Event(menu_id, "clicked", 0, timestamp)` on `id`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item has no menu path or the D-Bus call fails.
    pub async fn click_menu_item(&self, id: &str, menu_id: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, menu_path, DBUSMENU_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0u32, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
        proxy
            .call_method("Event", &(menu_id, "clicked", Value::I32(0), timestamp))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }
}

fn remove_items_for_bus(registry: &Arc<RwLock<WatcherRegistry>>, dead_bus: &str) -> Vec<String> {
    let mut guard = registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let keys: Vec<String> = guard
        .items
        .iter()
        .filter(|(_, (bus, _))| bus == dead_bus)
        .map(|(k, _)| k.clone())
        .collect();
    for key in &keys {
        guard.items.remove(key);
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn symbolic_icon_detection_handles_freedesktop_variants() {
        assert!(is_symbolic_icon("network-wireless-symbolic"));
        assert!(is_symbolic_icon("audio-volume-high-symbolic.svg"));
        assert!(is_symbolic_icon(
            "/usr/share/icons/Adwaita/weather-clear-symbolic-rtl.svg"
        ));
        assert!(is_symbolic_icon("foo.symbolic.png"));
        assert!(!is_symbolic_icon("firefox"));
        assert!(!is_symbolic_icon("hokum"));
        assert!(!is_symbolic_icon(""));
    }

    #[test]
    fn sni_key_parsing_and_filtering() {
        assert_eq!(
            parse_sni_service_key("org.kde.StatusNotifierItem-123-1", None),
            Some((
                "org.kde.StatusNotifierItem-123-1".to_owned(),
                "/StatusNotifierItem".to_owned()
            ))
        );
        assert_eq!(
            parse_sni_service_key("/org/ayatana/NotificationItem/hokum", Some(":1.88")),
            Some((
                ":1.88".to_owned(),
                "/org/ayatana/NotificationItem/hokum".to_owned()
            ))
        );
        assert_eq!(
            parse_sni_service_key(":1.42/Menu/Item", None),
            Some((":1.42".to_owned(), "/Menu/Item".to_owned()))
        );

        let items = vec![
            TrayItem {
                service_key: ":1.1/StatusNotifierItem".to_owned(),
                bus_name: ":1.1".to_owned(),
                object_path: "/StatusNotifierItem".to_owned(),
                id: "hokum".to_owned(),
                title: "Hokum".to_owned(),
                status: TrayStatus::Active,
                icon_name: Some("hokum-symbolic".to_owned()),
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: true,
                pixmap: None,
                tooltip_title: Some("Notifications".to_owned()),
                tooltip_description: None,
                item_is_menu: false,
                menu_path: Some("/MenuBar".to_owned()),
            },
            TrayItem {
                service_key: ":1.2/StatusNotifierItem".to_owned(),
                bus_name: ":1.2".to_owned(),
                object_path: "/StatusNotifierItem".to_owned(),
                id: "passive-app".to_owned(),
                title: "Hidden".to_owned(),
                status: TrayStatus::Passive,
                icon_name: None,
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: false,
                pixmap: None,
                tooltip_title: None,
                tooltip_description: None,
                item_is_menu: false,
                menu_path: None,
            },
            TrayItem {
                service_key: ":1.3/StatusNotifierItem".to_owned(),
                bus_name: ":1.3".to_owned(),
                object_path: "/StatusNotifierItem".to_owned(),
                id: "localsend".to_owned(),
                title: "LocalSend".to_owned(),
                status: TrayStatus::Active,
                icon_name: None,
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: false,
                pixmap: None,
                tooltip_title: None,
                tooltip_description: None,
                item_is_menu: false,
                menu_path: None,
            },
        ];

        let filtered = filter_visible_items(&items, true);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "hokum");
        assert_eq!(filtered[0].display_tooltip(), "Notifications");

        let keep_all_active = filter_visible_items(&items, false);
        assert_eq!(keep_all_active.len(), 2);
    }

    #[test]
    fn resolves_xdg_icons_and_argb_pixmap_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        let icon_dir = dir.path().join("hicolor/scalable/status");
        fs::create_dir_all(&icon_dir).expect("mkdir");
        let svg_path = icon_dir.join("demo-symbolic.svg");
        fs::write(&svg_path, "<svg/>").expect("write svg");

        let resolved = resolve_xdg_icon("demo-symbolic", None, &[dir.path().to_path_buf()]);
        assert_eq!(resolved.as_deref(), Some(svg_path.as_path()));

        let pix = vec![
            (16, 16, vec![0u8; 16 * 16 * 4]),
            (32, 32, vec![0u8; 32 * 32 * 4]),
            (64, 64, vec![0u8; 64 * 64 * 4]),
        ];
        let best = select_best_pixmap(&pix).expect("best pixmap");
        assert_eq!(best.width, 32);
        assert_eq!(best.height, 32);
        assert!(best.has_pixels);

        // ARGB32 [A=0xFF, R=0x11, G=0x22, B=0x33] -> RGBA [0x11, 0x22, 0x33, 0xFF]
        assert_eq!(
            argb32_to_rgba8888(&[0xFF, 0x11, 0x22, 0x33]),
            vec![0x11, 0x22, 0x33, 0xFF]
        );
    }

    #[test]
    fn parses_recursive_dbusmenu_tree() {
        let mut child_props = HashMap::new();
        child_props.insert(
            "label".to_owned(),
            OwnedValue::from(zbus::zvariant::Str::from("Quit")),
        );
        child_props.insert("enabled".to_owned(), OwnedValue::from(true));
        child_props.insert(
            "toggle-type".to_owned(),
            OwnedValue::from(zbus::zvariant::Str::from("checkmark")),
        );
        child_props.insert("toggle-state".to_owned(), OwnedValue::from(1i32));
        let child_tuple: RawDbusMenuNode = (2, child_props, Vec::new());

        let mut sep_props = HashMap::new();
        sep_props.insert(
            "type".to_owned(),
            OwnedValue::from(zbus::zvariant::Str::from("separator")),
        );
        let sep_tuple: RawDbusMenuNode = (3, sep_props, Vec::new());

        let root_children = vec![
            OwnedValue::try_from(Value::from(child_tuple)).expect("child value"),
            OwnedValue::try_from(Value::from(sep_tuple)).expect("sep value"),
        ];
        let root: RawDbusMenuNode = (0, HashMap::new(), root_children);

        let parsed = parse_dbusmenu_node(&root);
        assert_eq!(parsed.id, 0);
        assert_eq!(parsed.children.len(), 2);
        assert_eq!(parsed.children[0].id, 2);
        assert_eq!(parsed.children[0].label, "Quit");
        assert_eq!(parsed.children[0].toggle_type.as_deref(), Some("checkmark"));
        assert_eq!(parsed.children[0].toggle_state, Some(1));
        assert!(!parsed.children[0].is_separator);
        assert!(parsed.children[1].is_separator);
    }
}
