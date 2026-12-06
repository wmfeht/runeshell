//! NetworkManager D-Bus client (`org.freedesktop.NetworkManager`), `/sys/class/net` live rate
//! calculation, and safe Omarchy network command wrappers (`--password-stdin`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::PropertiesProxy;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

use crate::ServiceError;
use crate::io_host::{ProcessRunSpec, process_run};

const DEFAULT_NETWORK_CMD_TIMEOUT_MS: u64 = 30_000;

pub const NM_BUS_NAME: &str = "org.freedesktop.NetworkManager";
pub const NM_OBJECT_PATH: &str = "/org/freedesktop/NetworkManager";
pub const NM_INTERFACE: &str = "org.freedesktop.NetworkManager";
pub const NM_DEVICE_INTERFACE: &str = "org.freedesktop.NetworkManager.Device";
pub const NM_WIRED_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wired";
pub const NM_WIRELESS_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
pub const NM_AP_INTERFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
pub const NM_IP4CONFIG_INTERFACE: &str = "org.freedesktop.NetworkManager.IP4Config";

const NM_DEVICE_TYPE_ETHERNET: u32 = 1;
const NM_DEVICE_TYPE_WIFI: u32 = 2;
const NM_DEVICE_STATE_ACTIVATED: u32 = 100;

/// NetworkManager connectivity status (`NMConnectivityState`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectivityState {
    #[default]
    Unknown,
    None,
    Portal,
    Limited,
    Full,
}

impl ConnectivityState {
    /// Converts NetworkManager's `u32` connectivity enum (`0..=4`).
    #[must_use]
    pub const fn from_nm_u32(val: u32) -> Self {
        match val {
            1 => Self::None,
            2 => Self::Portal,
            3 => Self::Limited,
            4 => Self::Full,
            _ => Self::Unknown,
        }
    }
}

/// Primary active link transport kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkKind {
    #[default]
    Disconnected,
    Ethernet,
    Wifi,
}

/// Discovered Wi-Fi access point from NetworkManager.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiAccessPoint {
    pub ssid: String,
    pub bssid: String,
    pub strength: u8,
    pub frequency_mhz: u32,
    pub band: String,
    pub secured: bool,
    pub active: bool,
}

/// Summary of a NetworkManager network device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkDeviceInfo {
    pub object_path: String,
    pub iface: String,
    pub kind: NetworkKind,
    pub state: u32,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mbps: Option<u32>,
}

/// Raw byte counters read from `/sys/class/net/<iface>/statistics/{rx,tx}_bytes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IfaceByteCounters {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

/// Live interface throughput rates and cumulative totals.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkStats {
    pub iface: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_bytes_per_sec: f64,
    pub tx_bytes_per_sec: f64,
}

/// Reactive network state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkSnapshot {
    pub available: bool,
    pub wireless_enabled: bool,
    pub connectivity: ConnectivityState,
    pub active_kind: NetworkKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_iface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_ssid: Option<String>,
    pub signal_strength: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ethernet_speed_mbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    pub devices: Vec<NetworkDeviceInfo>,
    pub access_points: Vec<WifiAccessPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<NetworkStats>,
}

/// Classifies a Wi-Fi channel frequency in MHz into `"2.4ghz"`, `"5ghz"`, or `"6ghz"`.
#[must_use]
pub const fn frequency_to_band(freq_mhz: u32) -> &'static str {
    match freq_mhz {
        2400..=2500 => "2.4ghz",
        5000..=5924 => "5ghz",
        5925..=7125 => "6ghz",
        _ => "unknown",
    }
}

/// Reads cumulative RX/TX byte counters from `<sys_net_root>/<iface>/statistics/{rx,tx}_bytes`.
///
/// # Errors
/// Returns [`ServiceError::Io`] or [`ServiceError::InvalidArgs`] if the interface or stat files
/// cannot be read or parsed.
pub fn read_iface_bytes(
    sys_net_root: &Path,
    iface: &str,
) -> Result<IfaceByteCounters, ServiceError> {
    let trimmed = iface.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains("..") {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid network interface name: {iface}"
        )));
    }
    let stats_dir = sys_net_root.join(trimmed).join("statistics");
    let rx_raw = fs::read_to_string(stats_dir.join("rx_bytes"))?;
    let tx_raw = fs::read_to_string(stats_dir.join("tx_bytes"))?;
    let rx_bytes = rx_raw
        .trim()
        .parse::<u64>()
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid rx_bytes: {e}")))?;
    let tx_bytes = tx_raw
        .trim()
        .parse::<u64>()
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid tx_bytes: {e}")))?;
    Ok(IfaceByteCounters { rx_bytes, tx_bytes })
}

/// Computes live RX/TX byte rates between two counter snapshots taken `elapsed_secs` apart.
#[must_use]
pub fn compute_net_rates(
    iface: &str,
    prev: IfaceByteCounters,
    curr: IfaceByteCounters,
    elapsed_secs: f64,
) -> NetworkStats {
    let (rx_rate, tx_rate) = if elapsed_secs > 0.0 && elapsed_secs.is_finite() {
        let rx_delta = curr.rx_bytes.saturating_sub(prev.rx_bytes);
        let tx_delta = curr.tx_bytes.saturating_sub(prev.tx_bytes);
        (
            rx_delta as f64 / elapsed_secs,
            tx_delta as f64 / elapsed_secs,
        )
    } else {
        (0.0, 0.0)
    };
    NetworkStats {
        iface: iface.to_owned(),
        rx_bytes: curr.rx_bytes,
        tx_bytes: curr.tx_bytes,
        rx_bytes_per_sec: rx_rate,
        tx_bytes_per_sec: tx_rate,
    }
}

/// Builds argv for `omarchy-network-wifi` connect invocations.
///
/// SECURITY INVARIANT: The Wi-Fi passphrase is NEVER placed in argv; when `has_password` is `true`,
/// `--password-stdin` is passed so the secret is piped exclusively over child stdin.
#[must_use]
pub fn build_wifi_connect_args(
    ssid: &str,
    bssid: Option<&str>,
    band: Option<&str>,
    has_password: bool,
) -> Vec<String> {
    let mut args = vec!["connect".to_owned(), ssid.to_owned()];
    if let Some(b) = bssid.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--bssid".to_owned());
        args.push(b.to_owned());
    }
    if let Some(band_val) = band.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--band".to_owned());
        args.push(band_val.to_owned());
    }
    if has_password {
        args.push("--password-stdin".to_owned());
    }
    args
}

/// Runs `program` with `args`, optionally piping `stdin_secret` over stdin (never in argv),
/// enforcing `.kill_on_drop(true)` and a bounded timeout.
///
/// # Errors
/// Returns [`ServiceError`] if spawning fails, the command times out, or it exits non-zero.
pub async fn run_command_with_stdin(
    program: &str,
    args: &[String],
    stdin_secret: Option<&str>,
) -> Result<String, ServiceError> {
    let stdin_payload = stdin_secret.map(|secret| {
        if secret.ends_with('\n') {
            secret.to_owned()
        } else {
            format!("{secret}\n")
        }
    });

    let res = process_run(ProcessRunSpec {
        program: program.to_owned(),
        args: args.to_vec(),
        stdin: stdin_payload,
        timeout_ms: Some(DEFAULT_NETWORK_CMD_TIMEOUT_MS),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;

    if res.timed_out {
        return Err(ServiceError::Dbus(format!(
            "{program} timed out after {DEFAULT_NETWORK_CMD_TIMEOUT_MS}ms"
        )));
    }
    if res.exit_code == 0 {
        Ok(res.stdout.trim().to_owned())
    } else {
        let stderr = res.stderr.trim();
        let stdout = res.stdout.trim();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        Err(ServiceError::Dbus(format!(
            "{program} failed (code {}): {msg}",
            res.exit_code
        )))
    }
}

struct LastSample {
    iface: String,
    counters: IfaceByteCounters,
    at: Instant,
}

struct NetworkServiceInner {
    snapshot: RwLock<NetworkSnapshot>,
    connection: AsyncMutex<Option<Connection>>,
    sys_net_root: PathBuf,
    last_sample: Mutex<Option<LastSample>>,
}

/// Reactive NetworkManager + `/sys/class/net` + Omarchy network helper service.
#[derive(Clone)]
pub struct NetworkService {
    inner: Arc<NetworkServiceInner>,
}

impl NetworkService {
    /// Creates an offline [`NetworkService`] without probing system D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self::with_sys_net_root(PathBuf::from("/sys/class/net"))
    }

    /// Creates an offline [`NetworkService`] rooted at an explicit `sys_net_root` for tests.
    #[must_use]
    pub fn with_sys_net_root(sys_net_root: PathBuf) -> Self {
        Self {
            inner: Arc::new(NetworkServiceInner {
                snapshot: RwLock::new(NetworkSnapshot::default()),
                connection: AsyncMutex::new(None),
                sys_net_root,
                last_sample: Mutex::new(None),
            }),
        }
    }

    /// Returns a cloned copy of the latest [`NetworkSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> NetworkSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot directly (useful for headless tests).
    pub fn set_snapshot(&self, snapshot: NetworkSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Samples `/sys/class/net/<iface>/statistics/{rx,tx}_bytes` for the specified (or currently
    /// active) interface and computes live RX/TX rates since the previous sample.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no interface is active or the sysfs counters cannot be read.
    pub fn sample_stats(&self, iface_override: Option<&str>) -> Result<NetworkStats, ServiceError> {
        let iface = match iface_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => name.to_owned(),
            None => self.snapshot().active_iface.ok_or_else(|| {
                ServiceError::InvalidArgs("no active network interface".to_owned())
            })?,
        };
        let curr = read_iface_bytes(&self.inner.sys_net_root, &iface)?;
        let now = Instant::now();
        let stats = {
            let mut guard = self
                .inner
                .last_sample
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let computed = match guard.as_ref() {
                Some(prev) if prev.iface == iface => {
                    let elapsed = now.saturating_duration_since(prev.at).as_secs_f64();
                    compute_net_rates(&iface, prev.counters, curr, elapsed)
                }
                _ => compute_net_rates(&iface, curr, curr, 0.0),
            };
            *guard = Some(LastSample {
                iface,
                counters: curr,
                at: now,
            });
            computed
        };
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stats = Some(stats.clone());
        Ok(stats)
    }

    /// Starts the async system D-Bus NetworkManager watcher on `rt`.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(NetworkSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::system().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "system D-Bus unavailable; network service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            service.refresh_from_dbus(&conn, &on_change).await;

            let props_proxy = PropertiesProxy::builder(&conn)
                .destination(NM_BUS_NAME)
                .ok()
                .and_then(|b| b.path(NM_OBJECT_PATH).ok());
            let built_props = match props_proxy {
                Some(b) => b.build().await.ok(),
                None => None,
            };
            let mut props_stream = match &built_props {
                Some(p) => p.receive_properties_changed().await.ok(),
                None => None,
            };

            let nm_proxy = Proxy::new(&conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
                .await
                .ok();
            let mut state_stream = match &nm_proxy {
                Some(p) => p.receive_signal("StateChanged").await.ok(),
                None => None,
            };

            let had_streams = props_stream.is_some() || state_stream.is_some();

            while running.load(Ordering::Acquire) {
                if had_streams && props_stream.is_none() && state_stream.is_none() {
                    tracing::debug!("all NetworkManager D-Bus streams closed; exiting watcher");
                    break;
                }
                tokio::select! {
                    sig_opt = async {
                        match props_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn, &on_change).await;
                            }
                            None => {
                                tracing::debug!("NetworkManager PropertiesChanged stream closed");
                                props_stream = None;
                            }
                        }
                    }
                    sig_opt = async {
                        match state_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn, &on_change).await;
                            }
                            None => {
                                tracing::debug!("NetworkManager StateChanged stream closed");
                                state_stream = None;
                            }
                        }
                    }
                    () = tokio::time::sleep(Duration::from_secs(30)) => {
                        if running.load(Ordering::Acquire) {
                            service.refresh_from_dbus(&conn, &on_change).await;
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
        })
    }

    async fn refresh_from_dbus(
        &self,
        conn: &Connection,
        on_change: &Arc<impl Fn(NetworkSnapshot) + Send + Sync + 'static>,
    ) {
        let Ok(nm) = Proxy::new(conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE).await else {
            return;
        };
        let wireless_res = nm.get_property::<bool>("WirelessEnabled").await;
        let connectivity_res = nm.get_property::<u32>("Connectivity").await;
        let devices_res = nm.get_property::<Vec<OwnedObjectPath>>("Devices").await;

        let available = wireless_res.is_ok() || connectivity_res.is_ok() || devices_res.is_ok();
        if !available {
            return;
        }
        let wireless_enabled = wireless_res.unwrap_or(false);
        let connectivity = connectivity_res
            .map(ConnectivityState::from_nm_u32)
            .unwrap_or(ConnectivityState::Unknown);
        let device_paths = devices_res.unwrap_or_default();

        let mut devices = Vec::new();
        let mut access_points = Vec::new();
        let mut active_ssid: Option<String> = None;
        let mut signal_strength: u8 = 0;

        for path in device_paths {
            let path_str = path.to_string();
            let Ok(dev_proxy) =
                Proxy::new(conn, NM_BUS_NAME, path_str.as_str(), NM_DEVICE_INTERFACE).await
            else {
                continue;
            };
            let dev_type = dev_proxy
                .get_property::<u32>("DeviceType")
                .await
                .unwrap_or(0);
            let kind = match dev_type {
                NM_DEVICE_TYPE_ETHERNET => NetworkKind::Ethernet,
                NM_DEVICE_TYPE_WIFI => NetworkKind::Wifi,
                _ => continue,
            };
            let iface = dev_proxy
                .get_property::<String>("Interface")
                .await
                .unwrap_or_default();
            let state = dev_proxy.get_property::<u32>("State").await.unwrap_or(0);
            let connected = state == NM_DEVICE_STATE_ACTIVATED;

            let (ipv4_address, gateway) =
                match dev_proxy.get_property::<OwnedObjectPath>("Ip4Config").await {
                    Ok(ip4_path) if ip4_path.as_str() != "/" => {
                        fetch_ip4_info(conn, ip4_path.as_str()).await
                    }
                    _ => (None, None),
                };

            let speed_mbps = if kind == NetworkKind::Ethernet {
                match Proxy::new(conn, NM_BUS_NAME, path_str.as_str(), NM_WIRED_INTERFACE).await {
                    Ok(wired) => wired
                        .get_property::<u32>("Speed")
                        .await
                        .ok()
                        .filter(|s| *s > 0),
                    Err(_) => None,
                }
            } else {
                None
            };

            if kind == NetworkKind::Wifi
                && let Ok(wifi) =
                    Proxy::new(conn, NM_BUS_NAME, path_str.as_str(), NM_WIRELESS_INTERFACE).await
            {
                let active_ap_path = wifi
                    .get_property::<OwnedObjectPath>("ActiveAccessPoint")
                    .await
                    .ok()
                    .map(|p| p.to_string())
                    .filter(|p| p != "/");

                let ap_paths = wifi
                    .get_property::<Vec<OwnedObjectPath>>("AccessPoints")
                    .await
                    .unwrap_or_default();
                let mut by_ssid: HashMap<String, WifiAccessPoint> = HashMap::new();
                for ap_path in ap_paths {
                    let ap_str = ap_path.to_string();
                    if let Some(ap) =
                        fetch_access_point(conn, &ap_str, active_ap_path.as_deref()).await
                    {
                        if ap.active {
                            active_ssid = Some(ap.ssid.clone());
                            signal_strength = ap.strength;
                        }
                        by_ssid
                            .entry(ap.ssid.clone())
                            .and_modify(|existing| {
                                if ap.active
                                    || (!existing.active && ap.strength > existing.strength)
                                {
                                    *existing = ap.clone();
                                }
                            })
                            .or_insert(ap);
                    }
                }
                let mut list: Vec<WifiAccessPoint> = by_ssid.into_values().collect();
                list.sort_by(|a, b| {
                    b.active
                        .cmp(&a.active)
                        .then_with(|| b.strength.cmp(&a.strength))
                        .then_with(|| a.ssid.cmp(&b.ssid))
                });
                access_points = list;
            }

            devices.push(NetworkDeviceInfo {
                object_path: path_str,
                iface,
                kind,
                state,
                connected,
                ipv4_address,
                gateway,
                speed_mbps,
            });
        }

        // Prefer connected Ethernet over connected Wi-Fi (matches Omarchy bar parity).
        let primary = devices
            .iter()
            .find(|d| d.connected && d.kind == NetworkKind::Ethernet)
            .or_else(|| {
                devices
                    .iter()
                    .find(|d| d.connected && d.kind == NetworkKind::Wifi)
            });

        let (active_kind, active_iface, ethernet_speed_mbps, ipv4_address, gateway) = match primary
        {
            Some(dev) => (
                dev.kind,
                Some(dev.iface.clone()),
                dev.speed_mbps,
                dev.ipv4_address.clone(),
                dev.gateway.clone(),
            ),
            None => (NetworkKind::Disconnected, None, None, None, None),
        };

        let existing_stats = self.snapshot().stats;
        let next = NetworkSnapshot {
            available: true,
            wireless_enabled,
            connectivity,
            active_kind,
            active_iface,
            active_ssid,
            signal_strength,
            ethernet_speed_mbps,
            ipv4_address,
            gateway,
            devices,
            access_points,
            stats: existing_stats,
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

    async fn connection(&self) -> Result<Connection, ServiceError> {
        self.inner.connection.lock().await.clone().ok_or_else(|| {
            ServiceError::Dbus("NetworkManager system D-Bus not connected".to_owned())
        })
    }

    /// Triggers `RequestScan` on all Wi-Fi devices.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if system D-Bus is unavailable.
    pub async fn request_scan(&self) -> Result<(), ServiceError> {
        let conn = self.connection().await?;
        let wifi_paths: Vec<String> = self
            .snapshot()
            .devices
            .into_iter()
            .filter(|d| d.kind == NetworkKind::Wifi)
            .map(|d| d.object_path)
            .collect();
        let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();
        for path in wifi_paths {
            let proxy = Proxy::new(&conn, NM_BUS_NAME, path, NM_WIRELESS_INTERFACE)
                .await
                .map_err(|e| ServiceError::Dbus(e.to_string()))?;
            let _ = proxy
                .call_method("RequestScan", &(empty_opts.clone(),))
                .await;
        }
        Ok(())
    }

    /// Invokes `org.freedesktop.NetworkManager.CheckConnectivity`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if system D-Bus is unavailable or the call fails.
    pub async fn check_connectivity(&self) -> Result<ConnectivityState, ServiceError> {
        let conn = self.connection().await?;
        let nm = Proxy::new(&conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let reply = nm
            .call_method("CheckConnectivity", &())
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let code: u32 = reply
            .body()
            .deserialize()
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(ConnectivityState::from_nm_u32(code))
    }

    /// Enables or disables the Wi-Fi radio (`WirelessEnabled` property).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if system D-Bus is unavailable or rejects the change.
    pub async fn set_wireless_enabled(&self, enabled: bool) -> Result<(), ServiceError> {
        let conn = self.connection().await?;
        let nm = Proxy::new(&conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        nm.set_property("WirelessEnabled", enabled)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Disconnects a network device by interface name (or the currently active interface).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the device is not found or D-Bus rejects the call.
    pub async fn disconnect(&self, iface: Option<&str>) -> Result<(), ServiceError> {
        let snap = self.snapshot();
        let target_iface = iface
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(snap.active_iface.as_deref())
            .ok_or_else(|| ServiceError::InvalidArgs("no interface to disconnect".to_owned()))?;
        let dev = snap
            .devices
            .iter()
            .find(|d| d.iface == target_iface)
            .ok_or_else(|| {
                ServiceError::InvalidArgs(format!("unknown network interface: {target_iface}"))
            })?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(
            &conn,
            NM_BUS_NAME,
            dev.object_path.as_str(),
            NM_DEVICE_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("Disconnect", &())
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Connects to a Wi-Fi network via `omarchy-network-wifi`, strictly piping any passphrase over
    /// `stdin` with `--password-stdin` (never via argv).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `omarchy-network-wifi` fails.
    pub async fn wifi_connect(
        &self,
        ssid: &str,
        password: Option<&str>,
        bssid: Option<&str>,
        band: Option<&str>,
    ) -> Result<String, ServiceError> {
        let args = build_wifi_connect_args(ssid, bssid, band, password.is_some());
        run_command_with_stdin("omarchy-network-wifi", &args, password).await
    }

    /// Forgets a saved Wi-Fi profile via `omarchy-network-wifi forget <ssid>`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `omarchy-network-wifi` fails.
    pub async fn wifi_forget(&self, ssid: &str) -> Result<String, ServiceError> {
        let args = vec!["forget".to_owned(), ssid.to_owned()];
        run_command_with_stdin("omarchy-network-wifi", &args, None).await
    }

    /// Configures preferred Wi-Fi band via `omarchy-network-band`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `omarchy-network-band` fails.
    pub async fn set_band(&self, band: &str) -> Result<String, ServiceError> {
        let args = vec![band.to_owned()];
        run_command_with_stdin("omarchy-network-band", &args, None).await
    }

    /// Configures DNS resolver preset or custom server via `omarchy-dns`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `omarchy-dns` fails.
    pub async fn set_dns(&self, mode: &str, custom: Option<&str>) -> Result<String, ServiceError> {
        let mut args = vec![mode.to_owned()];
        if let Some(c) = custom.map(str::trim).filter(|s| !s.is_empty()) {
            args.push(c.to_owned());
        }
        run_command_with_stdin("omarchy-dns", &args, None).await
    }

    /// Opens the captive portal login flow via `omarchy-network-captive-portal`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `omarchy-network-captive-portal` fails.
    pub async fn open_captive_portal(&self) -> Result<String, ServiceError> {
        run_command_with_stdin("omarchy-network-captive-portal", &[], None).await
    }
}

async fn fetch_ip4_info(conn: &Connection, ip4_path: &str) -> (Option<String>, Option<String>) {
    let Ok(proxy) = Proxy::new(conn, NM_BUS_NAME, ip4_path, NM_IP4CONFIG_INTERFACE).await else {
        return (None, None);
    };
    let gateway = proxy
        .get_property::<String>("Gateway")
        .await
        .ok()
        .filter(|s| !s.trim().is_empty());
    let address = proxy
        .get_property::<Vec<HashMap<String, OwnedValue>>>("AddressData")
        .await
        .ok()
        .and_then(|list| {
            list.into_iter().find_map(|entry| {
                entry
                    .get("address")
                    .and_then(|v| String::try_from(v.clone()).ok())
                    .filter(|s| !s.is_empty())
            })
        });
    (address, gateway)
}

async fn fetch_access_point(
    conn: &Connection,
    ap_path: &str,
    active_ap_path: Option<&str>,
) -> Option<WifiAccessPoint> {
    let proxy = Proxy::new(conn, NM_BUS_NAME, ap_path, NM_AP_INTERFACE)
        .await
        .ok()?;
    let ssid_bytes = proxy.get_property::<Vec<u8>>("Ssid").await.ok()?;
    let ssid = String::from_utf8_lossy(&ssid_bytes).trim().to_owned();
    if ssid.is_empty() {
        return None;
    }
    let bssid = proxy
        .get_property::<String>("HwAddress")
        .await
        .unwrap_or_default();
    let strength = proxy.get_property::<u8>("Strength").await.unwrap_or(0);
    let frequency_mhz = proxy.get_property::<u32>("Frequency").await.unwrap_or(0);
    let flags = proxy.get_property::<u32>("Flags").await.unwrap_or(0);
    let wpa_flags = proxy.get_property::<u32>("WpaFlags").await.unwrap_or(0);
    let rsn_flags = proxy.get_property::<u32>("RsnFlags").await.unwrap_or(0);
    let secured = (flags != 0) || (wpa_flags != 0) || (rsn_flags != 0);
    let active = active_ap_path == Some(ap_path);

    Some(WifiAccessPoint {
        ssid,
        bssid,
        strength,
        frequency_mhz,
        band: frequency_to_band(frequency_mhz).to_owned(),
        secured,
        active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_class_net_reads_counters_and_computes_rate_deltas() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stats_dir = dir.path().join("wlan0/statistics");
        fs::create_dir_all(&stats_dir).expect("mkdir");
        fs::write(stats_dir.join("rx_bytes"), "10000\n").expect("write rx");
        fs::write(stats_dir.join("tx_bytes"), "2000\n").expect("write tx");

        let c1 = read_iface_bytes(dir.path(), "wlan0").expect("read c1");
        assert_eq!(c1.rx_bytes, 10_000);
        assert_eq!(c1.tx_bytes, 2_000);

        fs::write(stats_dir.join("rx_bytes"), "25000\n").expect("write rx2");
        fs::write(stats_dir.join("tx_bytes"), "5000\n").expect("write tx2");
        let c2 = read_iface_bytes(dir.path(), "wlan0").expect("read c2");

        let rates = compute_net_rates("wlan0", c1, c2, 1.5);
        assert_eq!(rates.iface, "wlan0");
        assert_eq!(rates.rx_bytes, 25_000);
        assert_eq!(rates.tx_bytes, 5_000);
        assert!((rates.rx_bytes_per_sec - 10_000.0).abs() < 1e-6);
        assert!((rates.tx_bytes_per_sec - 2_000.0).abs() < 1e-6);

        // Rejects path traversal in interface name.
        assert!(read_iface_bytes(dir.path(), "../etc").is_err());
    }

    #[test]
    fn wifi_connect_args_never_include_passphrase_and_pipe_over_stdin() {
        let secret = "super-secret-wpa3-passphrase";
        let args = build_wifi_connect_args(
            "MyOfficeWiFi",
            Some("AA:BB:CC:DD:EE:FF"),
            Some("5ghz"),
            true,
        );
        assert!(args.contains(&"--password-stdin".to_owned()));
        assert!(!args.iter().any(|a| a.contains(secret)));

        // End-to-end async stdin piping check using `/bin/cat`.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let echoed = rt
            .block_on(run_command_with_stdin("cat", &[], Some(secret)))
            .expect("cat stdin");
        assert_eq!(echoed, secret);
    }

    #[test]
    fn connectivity_and_frequency_band_mapping() {
        assert_eq!(ConnectivityState::from_nm_u32(4), ConnectivityState::Full);
        assert_eq!(ConnectivityState::from_nm_u32(2), ConnectivityState::Portal);
        assert_eq!(
            ConnectivityState::from_nm_u32(3),
            ConnectivityState::Limited
        );
        assert_eq!(ConnectivityState::from_nm_u32(1), ConnectivityState::None);
        assert_eq!(frequency_to_band(2437), "2.4ghz");
        assert_eq!(frequency_to_band(5180), "5ghz");
        assert_eq!(frequency_to_band(6115), "6ghz");
    }
}
