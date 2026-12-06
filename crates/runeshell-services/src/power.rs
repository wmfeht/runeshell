//! UPower battery & `net.hadess.PowerProfiles` D-Bus service plus 24-hour hourly battery usage
//! history persistence (`~/.local/state/omarchy/battery/usage.json`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::PropertiesProxy;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, Proxy};

use crate::ServiceError;
use crate::config::write_file_atomic;
use crate::network::run_command_with_stdin;

pub const UPOWER_BUS_NAME: &str = "org.freedesktop.UPower";
pub const UPOWER_OBJECT_PATH: &str = "/org/freedesktop/UPower";
pub const UPOWER_INTERFACE: &str = "org.freedesktop.UPower";
pub const UPOWER_DISPLAY_DEVICE_PATH: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
pub const UPOWER_DEVICE_INTERFACE: &str = "org.freedesktop.UPower.Device";

pub const POWER_PROFILES_BUS_NAME: &str = "net.hadess.PowerProfiles";
pub const POWER_PROFILES_OBJECT_PATH: &str = "/net/hadess/PowerProfiles";
pub const POWER_PROFILES_INTERFACE: &str = "net.hadess.PowerProfiles";

const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_DAY: u64 = 86_400;
const USAGE_PERSIST_MIN_INTERVAL_SECS: u64 = 60;
const USAGE_PERSIST_MIN_PCT_DELTA: f64 = 1.0;

/// UPower battery charge state (`UpDeviceState`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BatteryState {
    #[default]
    Unknown,
    Charging,
    Discharging,
    Empty,
    FullyCharged,
    PendingCharge,
    PendingDischarge,
}

impl BatteryState {
    /// Converts UPower's `u32` `State` property (`0..=6`).
    #[must_use]
    pub const fn from_upower_u32(code: u32) -> Self {
        match code {
            1 => Self::Charging,
            2 => Self::Discharging,
            3 => Self::Empty,
            4 => Self::FullyCharged,
            5 => Self::PendingCharge,
            6 => Self::PendingDischarge,
            _ => Self::Unknown,
        }
    }

    /// Returns `true` when the battery is actively charging or topped off on AC.
    #[must_use]
    pub const fn is_charging_or_full(self) -> bool {
        matches!(
            self,
            Self::Charging | Self::FullyCharged | Self::PendingCharge
        )
    }
}

/// Snapshot of `org.freedesktop.UPower` `DisplayDevice`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatterySnapshot {
    pub is_present: bool,
    pub percentage: f64,
    pub state: BatteryState,
    pub time_to_empty: i64,
    pub time_to_full: i64,
    pub energy: f64,
    pub energy_rate: f64,
    pub energy_full: f64,
    pub energy_full_design: f64,
    pub capacity: f64,
}

/// Snapshot of `net.hadess.PowerProfiles`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerProfileSnapshot {
    pub available: bool,
    pub active_profile: String,
    pub profiles: Vec<String>,
}

/// A single timestamped battery sample recorded to `usage.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatteryUsageSample {
    pub timestamp_secs: u64,
    pub percentage: f64,
    pub charging: bool,
    #[serde(default)]
    pub energy_rate_w: f64,
}

/// One hourly bucket aggregated over the rolling 24-hour usage window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HourlyBatteryBucket {
    pub hour_epoch: u64,
    pub avg_percentage: f64,
    pub min_percentage: f64,
    pub max_percentage: f64,
    pub charging: bool,
    pub sample_count: u32,
}

/// Persistent rolling 24-hour battery usage log (`~/.local/state/omarchy/battery/usage.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatteryUsageHistory {
    #[serde(default)]
    pub samples: Vec<BatteryUsageSample>,
}

impl BatteryUsageHistory {
    /// Loads existing usage history from `path`, returning an empty history if missing or invalid.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Persists the usage history atomically to `path`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if JSON serialization or atomic file replacement fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        let data = serde_json::to_vec_pretty(self)?;
        write_file_atomic(path, &data)?;
        Ok(())
    }

    /// Appends `sample` and prunes samples older than 24 hours relative to `now_secs`.
    pub fn record_sample(&mut self, mut sample: BatteryUsageSample, now_secs: u64) {
        sample.percentage = sample.percentage.clamp(0.0, 100.0);
        self.samples.push(sample);
        self.prune(now_secs);
    }

    /// Removes samples older than `SECONDS_PER_DAY` relative to `now_secs` and keeps chronological
    /// order.
    pub fn prune(&mut self, now_secs: u64) {
        let cutoff = now_secs.saturating_sub(SECONDS_PER_DAY);
        self.samples.retain(|s| s.timestamp_secs >= cutoff);
        self.samples.sort_by_key(|s| s.timestamp_secs);
    }

    /// Aggregates samples within the last 24 hours into at most 24 chronological hourly buckets.
    #[must_use]
    pub fn hourly_buckets(&self, now_secs: u64) -> Vec<HourlyBatteryBucket> {
        let cutoff = now_secs.saturating_sub(SECONDS_PER_DAY);
        let mut grouped: BTreeMap<u64, Vec<&BatteryUsageSample>> = BTreeMap::new();
        for sample in &self.samples {
            if sample.timestamp_secs < cutoff {
                continue;
            }
            let hour_epoch = (sample.timestamp_secs / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;
            grouped.entry(hour_epoch).or_default().push(sample);
        }

        let mut buckets: Vec<HourlyBatteryBucket> = grouped
            .into_iter()
            .map(|(hour_epoch, items)| {
                let count = u32::try_from(items.len()).unwrap_or(u32::MAX);
                let mut sum = 0.0;
                let mut min_p = f64::INFINITY;
                let mut max_p = f64::NEG_INFINITY;
                let mut charging_votes = 0usize;
                for item in &items {
                    sum += item.percentage;
                    min_p = min_p.min(item.percentage);
                    max_p = max_p.max(item.percentage);
                    if item.charging {
                        charging_votes += 1;
                    }
                }
                let avg = if items.is_empty() {
                    0.0
                } else {
                    sum / items.len() as f64
                };
                HourlyBatteryBucket {
                    hour_epoch,
                    avg_percentage: avg,
                    min_percentage: if min_p.is_finite() { min_p } else { 0.0 },
                    max_percentage: if max_p.is_finite() { max_p } else { 0.0 },
                    charging: charging_votes * 2 >= items.len(),
                    sample_count: count,
                }
            })
            .collect();

        if buckets.len() > 24 {
            let drain_count = buckets.len() - 24;
            buckets.drain(..drain_count);
        }
        buckets
    }
}

/// Aggregated UPower + PowerProfiles snapshot exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PowerSnapshot {
    pub available: bool,
    pub on_battery: bool,
    pub battery: BatterySnapshot,
    pub power_profiles: PowerProfileSnapshot,
    pub charge_limit_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charge_limit_percent: Option<u8>,
    pub usage_24h: Vec<HourlyBatteryBucket>,
}

/// Resolves the default Omarchy battery usage persistence path
/// (`~/.local/state/omarchy/battery/usage.json`).
#[must_use]
pub fn default_usage_json_path() -> PathBuf {
    if let Ok(xdg_state) = std::env::var("XDG_STATE_HOME")
        && !xdg_state.trim().is_empty()
    {
        return PathBuf::from(xdg_state).join("omarchy/battery/usage.json");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".local/state/omarchy/battery/usage.json");
    }
    PathBuf::from("/tmp/runeshell-battery-usage.json")
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Returns `true` when `sample` represents a meaningful change or sufficient elapsed time
/// (`>= 60s`, `>= 1%` change, or charging state transition) to justify persisting `usage.json`.
#[must_use]
pub fn should_persist_usage_sample(
    last: Option<(u64, f64, bool)>,
    sample: &BatteryUsageSample,
) -> bool {
    let Some((last_ts, last_pct, last_charging)) = last else {
        return true;
    };
    sample.timestamp_secs.saturating_sub(last_ts) >= USAGE_PERSIST_MIN_INTERVAL_SECS
        || (sample.percentage - last_pct).abs() >= USAGE_PERSIST_MIN_PCT_DELTA
        || sample.charging != last_charging
}

struct PowerServiceInner {
    snapshot: RwLock<PowerSnapshot>,
    connection: AsyncMutex<Option<Connection>>,
    usage_path: PathBuf,
    usage_history: Mutex<BatteryUsageHistory>,
    last_persisted_sample: Mutex<Option<(u64, f64, bool)>>,
}

/// Reactive UPower + `net.hadess.PowerProfiles` service with 24h usage persistence.
#[derive(Clone)]
pub struct PowerService {
    inner: Arc<PowerServiceInner>,
}

impl PowerService {
    /// Creates an offline [`PowerService`] using an explicit `usage_path` (no D-Bus calls).
    #[must_use]
    pub fn with_usage_path(usage_path: PathBuf) -> Self {
        let history = BatteryUsageHistory::load(&usage_path);
        let now = current_epoch_secs();
        let last_persisted = history
            .samples
            .last()
            .map(|s| (s.timestamp_secs, s.percentage, s.charging));
        let initial = PowerSnapshot {
            usage_24h: history.hourly_buckets(now),
            ..PowerSnapshot::default()
        };
        Self {
            inner: Arc::new(PowerServiceInner {
                snapshot: RwLock::new(initial),
                connection: AsyncMutex::new(None),
                usage_path,
                usage_history: Mutex::new(history),
                last_persisted_sample: Mutex::new(last_persisted),
            }),
        }
    }

    /// Creates an offline [`PowerService`] backed by the default Omarchy usage file path.
    #[must_use]
    pub fn offline() -> Self {
        Self::with_usage_path(default_usage_json_path())
    }

    /// Returns a cloned copy of the current [`PowerSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> PowerSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot directly (useful for headless tests).
    pub fn set_snapshot(&self, snapshot: PowerSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Records a battery usage sample, updates 24h hourly buckets, and saves atomically to disk.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting `usage.json` fails.
    pub fn record_usage_sample(
        &self,
        sample: BatteryUsageSample,
        now_secs: u64,
    ) -> Result<Vec<HourlyBatteryBucket>, ServiceError> {
        let sample_meta = (
            sample.timestamp_secs,
            sample.percentage.clamp(0.0, 100.0),
            sample.charging,
        );
        let (snapshot_to_save, buckets) = {
            let mut guard = self
                .inner
                .usage_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.record_sample(sample, now_secs);
            (guard.clone(), guard.hourly_buckets(now_secs))
        };
        snapshot_to_save.save_atomic(&self.inner.usage_path)?;
        *self
            .inner
            .last_persisted_sample
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sample_meta);
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage_24h = buckets.clone();
        Ok(buckets)
    }

    async fn maybe_record_usage_sample_async(&self, sample: BatteryUsageSample, now_secs: u64) {
        let should_write = {
            let last = *self
                .inner
                .last_persisted_sample
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            should_persist_usage_sample(last, &sample)
        };
        if !should_write {
            return;
        }
        let sample_meta = (
            sample.timestamp_secs,
            sample.percentage.clamp(0.0, 100.0),
            sample.charging,
        );
        let (history_clone, buckets) = {
            let mut guard = self
                .inner
                .usage_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.record_sample(sample, now_secs);
            (guard.clone(), guard.hourly_buckets(now_secs))
        };
        *self
            .inner
            .last_persisted_sample
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sample_meta);
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage_24h = buckets;

        let path = self.inner.usage_path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(err) = history_clone.save_atomic(&path) {
                tracing::debug!(error = %err, path = %path.display(), "failed to persist battery usage.json");
            }
        })
        .await;
    }

    /// Starts the async system D-Bus UPower & PowerProfiles watchers on `rt`.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(PowerSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::system().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "system D-Bus unavailable; power service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            service.refresh_from_dbus(&conn, &on_change).await;

            let upower_props = PropertiesProxy::builder(&conn)
                .destination(UPOWER_BUS_NAME)
                .ok()
                .and_then(|b| b.path(UPOWER_OBJECT_PATH).ok());
            let built_upower = match upower_props {
                Some(b) => b.build().await.ok(),
                None => None,
            };
            let mut upower_stream = match &built_upower {
                Some(p) => p.receive_properties_changed().await.ok(),
                None => None,
            };

            let display_props = PropertiesProxy::builder(&conn)
                .destination(UPOWER_BUS_NAME)
                .ok()
                .and_then(|b| b.path(UPOWER_DISPLAY_DEVICE_PATH).ok());
            let built_display = match display_props {
                Some(b) => b.build().await.ok(),
                None => None,
            };
            let mut display_stream = match &built_display {
                Some(p) => p.receive_properties_changed().await.ok(),
                None => None,
            };

            let profile_props = PropertiesProxy::builder(&conn)
                .destination(POWER_PROFILES_BUS_NAME)
                .ok()
                .and_then(|b| b.path(POWER_PROFILES_OBJECT_PATH).ok());
            let built_profiles = match profile_props {
                Some(b) => b.build().await.ok(),
                None => None,
            };
            let mut profiles_stream = match &built_profiles {
                Some(p) => p.receive_properties_changed().await.ok(),
                None => None,
            };

            let had_streams =
                upower_stream.is_some() || display_stream.is_some() || profiles_stream.is_some();

            while running.load(Ordering::Acquire) {
                if had_streams
                    && upower_stream.is_none()
                    && display_stream.is_none()
                    && profiles_stream.is_none()
                {
                    tracing::debug!("all power D-Bus streams closed; exiting power watcher");
                    break;
                }
                tokio::select! {
                    sig_opt = async {
                        match upower_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn, &on_change).await;
                            }
                            None => {
                                tracing::debug!("UPower PropertiesChanged stream closed");
                                upower_stream = None;
                            }
                        }
                    }
                    sig_opt = async {
                        match display_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn, &on_change).await;
                            }
                            None => {
                                tracing::debug!("UPower DisplayDevice PropertiesChanged stream closed");
                                display_stream = None;
                            }
                        }
                    }
                    sig_opt = async {
                        match profiles_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn, &on_change).await;
                            }
                            None => {
                                tracing::debug!("PowerProfiles PropertiesChanged stream closed");
                                profiles_stream = None;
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
        on_change: &Arc<impl Fn(PowerSnapshot) + Send + Sync + 'static>,
    ) {
        let mut available = false;
        let on_battery =
            match Proxy::new(conn, UPOWER_BUS_NAME, UPOWER_OBJECT_PATH, UPOWER_INTERFACE).await {
                Ok(up) => match up.get_property::<bool>("OnBattery").await {
                    Ok(v) => {
                        available = true;
                        v
                    }
                    Err(_) => false,
                },
                Err(_) => false,
            };

        let battery_opt = fetch_display_device(conn).await;
        if battery_opt.is_some() {
            available = true;
        }
        let battery = battery_opt.unwrap_or_default();
        if battery.is_present {
            let now = current_epoch_secs();
            self.maybe_record_usage_sample_async(
                BatteryUsageSample {
                    timestamp_secs: now,
                    percentage: battery.percentage,
                    charging: battery.state.is_charging_or_full(),
                    energy_rate_w: battery.energy_rate,
                },
                now,
            )
            .await;
        }

        let power_profiles = fetch_power_profiles(conn).await;
        if power_profiles.available {
            available = true;
        }

        let existing = self.snapshot();
        let usage_24h = {
            let guard = self
                .inner
                .usage_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.hourly_buckets(current_epoch_secs())
        };

        let next = PowerSnapshot {
            available,
            on_battery,
            battery,
            power_profiles,
            charge_limit_enabled: existing.charge_limit_enabled,
            charge_limit_percent: existing.charge_limit_percent,
            usage_24h,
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

    /// Sets the active power profile via `net.hadess.PowerProfiles` D-Bus (falling back to
    /// `omarchy-powerprofiles-set`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `profile` is empty or both D-Bus and CLI fail.
    pub async fn set_power_profile(&self, profile: &str) -> Result<(), ServiceError> {
        let trimmed = profile.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "power profile name must not be empty".to_owned(),
            ));
        }

        let conn_opt = self.inner.connection.lock().await.clone();
        if let Some(conn) = conn_opt
            && let Ok(proxy) = Proxy::new(
                &conn,
                POWER_PROFILES_BUS_NAME,
                POWER_PROFILES_OBJECT_PATH,
                POWER_PROFILES_INTERFACE,
            )
            .await
            && proxy.set_property("ActiveProfile", trimmed).await.is_ok()
        {
            self.inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .power_profiles
                .active_profile = trimmed.to_owned();
            return Ok(());
        }

        run_command_with_stdin("omarchy-powerprofiles-set", &[trimmed.to_owned()], None).await?;
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .power_profiles
            .active_profile = trimmed.to_owned();
        Ok(())
    }

    /// Configures the battery charge limit via `omarchy-battery-limit`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the helper fails.
    pub async fn set_charge_limit(
        &self,
        enabled: bool,
        percent: Option<u8>,
    ) -> Result<String, ServiceError> {
        let mut args = Vec::new();
        if enabled {
            let pct = percent.unwrap_or(80).clamp(40, 100);
            args.push(pct.to_string());
        } else {
            args.push("off".to_owned());
        }
        let out = run_command_with_stdin("omarchy-battery-limit", &args, None).await?;
        let mut guard = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.charge_limit_enabled = enabled;
        guard.charge_limit_percent = if enabled {
            Some(percent.unwrap_or(80).clamp(40, 100))
        } else {
            None
        };
        Ok(out)
    }

    /// Requests a one-time top-up to 100% via `omarchy-battery-limit --top-up`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the helper fails.
    pub async fn top_up_once(&self) -> Result<String, ServiceError> {
        run_command_with_stdin("omarchy-battery-limit", &["--top-up".to_owned()], None).await
    }
}

async fn fetch_display_device(conn: &Connection) -> Option<BatterySnapshot> {
    let props_proxy = PropertiesProxy::builder(conn)
        .destination(UPOWER_BUS_NAME)
        .ok()?
        .path(UPOWER_DISPLAY_DEVICE_PATH)
        .ok()?
        .build()
        .await
        .ok()?;
    let iface = zbus::names::InterfaceName::try_from(UPOWER_DEVICE_INTERFACE).ok()?;
    let all = props_proxy.get_all(iface).await.ok()?;

    Some(BatterySnapshot {
        is_present: prop_bool(&all, "IsPresent").unwrap_or(false),
        percentage: prop_f64(&all, "Percentage")
            .unwrap_or(0.0)
            .clamp(0.0, 100.0),
        state: prop_u32(&all, "State")
            .map(BatteryState::from_upower_u32)
            .unwrap_or(BatteryState::Unknown),
        time_to_empty: prop_i64(&all, "TimeToEmpty").unwrap_or(0),
        time_to_full: prop_i64(&all, "TimeToFull").unwrap_or(0),
        energy: prop_f64(&all, "Energy").unwrap_or(0.0),
        energy_rate: prop_f64(&all, "EnergyRate").unwrap_or(0.0),
        energy_full: prop_f64(&all, "EnergyFull").unwrap_or(0.0),
        energy_full_design: prop_f64(&all, "EnergyFullDesign").unwrap_or(0.0),
        capacity: prop_f64(&all, "Capacity").unwrap_or(100.0),
    })
}

async fn fetch_power_profiles(conn: &Connection) -> PowerProfileSnapshot {
    let Ok(proxy) = Proxy::new(
        conn,
        POWER_PROFILES_BUS_NAME,
        POWER_PROFILES_OBJECT_PATH,
        POWER_PROFILES_INTERFACE,
    )
    .await
    else {
        return PowerProfileSnapshot::default();
    };

    let Ok(active_profile) = proxy.get_property::<String>("ActiveProfile").await else {
        return PowerProfileSnapshot::default();
    };
    let raw_profiles = proxy
        .get_property::<Vec<HashMap<String, OwnedValue>>>("Profiles")
        .await
        .unwrap_or_default();
    let profiles: Vec<String> = raw_profiles
        .into_iter()
        .filter_map(|entry| {
            entry
                .get("Profile")
                .and_then(|v| String::try_from(v.clone()).ok())
        })
        .collect();

    PowerProfileSnapshot {
        available: true,
        active_profile,
        profiles,
    }
}

fn prop_bool(map: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    bool::try_from(map.get(key)?).ok()
}

fn prop_u32(map: &HashMap<String, OwnedValue>, key: &str) -> Option<u32> {
    u32::try_from(map.get(key)?).ok()
}

fn prop_i64(map: &HashMap<String, OwnedValue>, key: &str) -> Option<i64> {
    i64::try_from(map.get(key)?).ok()
}

fn prop_f64(map: &HashMap<String, OwnedValue>, key: &str) -> Option<f64> {
    f64::try_from(map.get(key)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_history_persists_prunes_and_aggregates_24h_hourly_buckets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage_path = dir.path().join("battery/usage.json");
        let svc = PowerService::with_usage_path(usage_path.clone());

        let base: u64 = 1_700_000_000;
        let now = base + 30 * SECONDS_PER_HOUR;

        // Sample older than 24h should be pruned.
        svc.record_usage_sample(
            BatteryUsageSample {
                timestamp_secs: base,
                percentage: 15.0,
                charging: false,
                energy_rate_w: 8.5,
            },
            now,
        )
        .expect("record old");

        // Two samples in the same hour bucket.
        let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR - SECONDS_PER_HOUR;
        svc.record_usage_sample(
            BatteryUsageSample {
                timestamp_secs: h1 + 60,
                percentage: 80.0,
                charging: false,
                energy_rate_w: 10.0,
            },
            now,
        )
        .expect("record h1a");
        svc.record_usage_sample(
            BatteryUsageSample {
                timestamp_secs: h1 + 1200,
                percentage: 70.0,
                charging: false,
                energy_rate_w: 11.0,
            },
            now,
        )
        .expect("record h1b");

        // One charging sample in the current hour bucket (clamped above 100).
        let h2 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;
        let buckets = svc
            .record_usage_sample(
                BatteryUsageSample {
                    timestamp_secs: h2 + 30,
                    percentage: 105.0,
                    charging: true,
                    energy_rate_w: 35.0,
                },
                now,
            )
            .expect("record h2");

        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0].hour_epoch, h1);
        assert_eq!(buckets[0].sample_count, 2);
        assert!((buckets[0].avg_percentage - 75.0).abs() < 1e-6);
        assert!((buckets[0].min_percentage - 70.0).abs() < 1e-6);
        assert!((buckets[0].max_percentage - 80.0).abs() < 1e-6);
        assert!(!buckets[0].charging);

        assert_eq!(buckets[1].hour_epoch, h2);
        assert!((buckets[1].avg_percentage - 100.0).abs() < 1e-6);
        assert!(buckets[1].charging);

        // Reloading from disk preserves persisted samples.
        let reloaded = BatteryUsageHistory::load(&usage_path);
        assert_eq!(reloaded.samples.len(), 3);
    }

    #[test]
    fn throttles_redundant_usage_persistence_within_60s() {
        let s0 = BatteryUsageSample {
            timestamp_secs: 1_000,
            percentage: 80.0,
            charging: false,
            energy_rate_w: 9.0,
        };
        assert!(should_persist_usage_sample(None, &s0));
        let last = Some((1_000, 80.0, false));

        // Tiny fluctuation within 60s should be throttled.
        let minor = BatteryUsageSample {
            timestamp_secs: 1_015,
            percentage: 79.8,
            charging: false,
            energy_rate_w: 9.1,
        };
        assert!(!should_persist_usage_sample(last, &minor));

        // >= 60s elapsed -> persist.
        let later = BatteryUsageSample {
            timestamp_secs: 1_060,
            percentage: 79.8,
            charging: false,
            energy_rate_w: 9.1,
        };
        assert!(should_persist_usage_sample(last, &later));

        // >= 1% jump -> persist immediately.
        let pct_jump = BatteryUsageSample {
            timestamp_secs: 1_010,
            percentage: 79.0,
            charging: false,
            energy_rate_w: 9.1,
        };
        assert!(should_persist_usage_sample(last, &pct_jump));

        // Charging state transition -> persist immediately.
        let plugged = BatteryUsageSample {
            timestamp_secs: 1_005,
            percentage: 80.0,
            charging: true,
            energy_rate_w: 30.0,
        };
        assert!(should_persist_usage_sample(last, &plugged));
    }

    #[test]
    fn battery_state_conversion() {
        assert_eq!(BatteryState::from_upower_u32(1), BatteryState::Charging);
        assert!(BatteryState::Charging.is_charging_or_full());
        assert_eq!(BatteryState::from_upower_u32(2), BatteryState::Discharging);
        assert!(!BatteryState::Discharging.is_charging_or_full());
        assert_eq!(BatteryState::from_upower_u32(4), BatteryState::FullyCharged);
        assert_eq!(BatteryState::from_upower_u32(99), BatteryState::Unknown);
    }
}
