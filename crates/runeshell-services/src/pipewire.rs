//! PipeWire audio node tracker (USB hotplug detection such as Shure MV7+, active playback stream
//! discovery for MPRIS prioritization, and normalized `-45..-15 dBFS` mic peak monitoring).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::io_host::{ProcessRunSpec, process_run};

const PW_DUMP_TIMEOUT_MS: u64 = 5_000;

pub const DBFS_FLOOR: f64 = -45.0;
pub const DBFS_CEIL: f64 = -15.0;
pub const DBFS_SILENCE: f64 = -96.0;

/// Metadata for a single discovered PipeWire audio node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipeWireNode {
    pub id: u32,
    pub name: String,
    pub description: String,
    pub media_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    pub state: String,
    pub is_mv7plus: bool,
    pub is_active_playback: bool,
    pub is_recording_mic: bool,
}

/// Normalized live microphone peak level for the `ScreenRecording` bar indicator.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicPeakSnapshot {
    pub active: bool,
    pub dbfs: f64,
    /// Normalized `0.0..=1.0` over `-45.0..=-15.0 dBFS`.
    pub normalized: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorder_app: Option<String>,
}

impl Default for MicPeakSnapshot {
    fn default() -> Self {
        Self {
            active: false,
            dbfs: DBFS_SILENCE,
            normalized: 0.0,
            node_id: None,
            recorder_app: None,
        }
    }
}

/// Aggregated PipeWire state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PipeWireSnapshot {
    pub available: bool,
    pub nodes: Vec<PipeWireNode>,
    pub mv7plus_connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mv7plus_node_id: Option<u32>,
    pub active_playback_apps: Vec<String>,
    pub mic_peak: MicPeakSnapshot,
}

/// Normalizes a decibel full-scale (`dBFS`) reading over `[-45.0, -15.0]` into `[0.0, 1.0]`.
#[must_use]
pub fn normalize_dbfs(dbfs: f64) -> f64 {
    if !dbfs.is_finite() {
        return 0.0;
    }
    ((dbfs - DBFS_FLOOR) / (DBFS_CEIL - DBFS_FLOOR)).clamp(0.0, 1.0)
}

/// Converts a linear normalized RMS/peak amplitude (`0.0..=1.0`) to `dBFS`, floored at `-96.0`.
#[must_use]
pub fn linear_to_dbfs(amplitude: f64) -> f64 {
    if !amplitude.is_finite() || amplitude <= 1e-5 {
        return DBFS_SILENCE;
    }
    (20.0 * amplitude.log10()).clamp(DBFS_SILENCE, 0.0)
}

/// Computes the peak `dBFS` level of a signed 16-bit little-endian PCM byte buffer.
#[must_use]
pub fn pcm_s16le_peak_dbfs(bytes: &[u8]) -> f64 {
    if bytes.len() < 2 {
        return DBFS_SILENCE;
    }
    let mut max_abs: i32 = 0;
    for &[lo, hi] in bytes.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes([lo, hi]);
        let abs = i32::from(sample).abs();
        if abs > max_abs {
            max_abs = abs;
        }
    }
    let linear = f64::from(max_abs) / 32_768.0;
    linear_to_dbfs(linear)
}

/// Returns `true` if a PipeWire node name or description matches a Shure MV7 / MV7+ USB microphone.
#[must_use]
pub fn is_mv7plus_node(name: &str, description: &str) -> bool {
    let name_l = name.to_ascii_lowercase();
    let desc_l = description.to_ascii_lowercase();
    let matches_str = |s: &str| {
        s.contains("shure_mv7")
            || s.contains("mv7+")
            || s.contains("shure mv7")
            || s.contains("mv7plus")
    };
    matches_str(&name_l) || matches_str(&desc_l)
}

/// Returns `true` if `app` is a known screen recorder capturing a microphone stream.
#[must_use]
pub fn is_screen_recorder_app(app: &str) -> bool {
    let lower = app.trim().to_ascii_lowercase();
    lower.contains("gpu-screen-recorder")
        || lower.contains("wf-recorder")
        || lower.contains("wl-screenrec")
        || lower == "obs"
}

/// Parses `pw-dump` JSON output into structured [`PipeWireNode`] entries.
///
/// # Errors
/// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
pub fn parse_pw_dump_json(raw: &str) -> Result<Vec<PipeWireNode>, ServiceError> {
    let entries: Vec<serde_json::Value> = serde_json::from_str(raw)?;
    let mut nodes = Vec::new();

    for entry in entries {
        let Some(kind) = entry.get("type").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if kind != "PipeWire:Interface:Node" {
            continue;
        }
        let Some(id_u64) = entry.get("id").and_then(serde_json::Value::as_u64) else {
            continue;
        };
        let Ok(id) = u32::try_from(id_u64) else {
            continue;
        };
        let info = entry.get("info");
        let state = info
            .and_then(|i| i.get("state"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let props = info.and_then(|i| i.get("props"));
        let get_prop = |k: &str| -> Option<String> {
            props
                .and_then(|p| p.get(k))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };

        let name = get_prop("node.name").unwrap_or_default();
        let description = get_prop("node.description")
            .or_else(|| get_prop("node.nick"))
            .unwrap_or_else(|| name.clone());
        let media_class = get_prop("media.class").unwrap_or_default();
        let app_name =
            get_prop("application.name").or_else(|| get_prop("application.process.binary"));

        let is_running = state.eq_ignore_ascii_case("running");
        let is_mv7plus = is_mv7plus_node(&name, &description);
        let is_active_playback = is_running
            && (media_class.eq_ignore_ascii_case("Stream/Output/Audio")
                || media_class.eq_ignore_ascii_case("Audio/Stream/Output"));
        let is_recording_mic = is_running
            && (media_class.eq_ignore_ascii_case("Stream/Input/Audio")
                || media_class.eq_ignore_ascii_case("Audio/Stream/Input"))
            && app_name.as_deref().is_some_and(is_screen_recorder_app);

        nodes.push(PipeWireNode {
            id,
            name,
            description,
            media_class,
            app_name,
            state,
            is_mv7plus,
            is_active_playback,
            is_recording_mic,
        });
    }

    nodes.sort_by_key(|n| n.id);
    Ok(nodes)
}

/// Builds a [`PipeWireSnapshot`] from parsed nodes and current mic peak reading.
#[must_use]
pub fn build_snapshot_from_nodes(
    nodes: Vec<PipeWireNode>,
    mut mic_peak: MicPeakSnapshot,
    available: bool,
) -> PipeWireSnapshot {
    let mv7_node = nodes.iter().find(|n| n.is_mv7plus);
    let mv7plus_connected = mv7_node.is_some();
    let mv7plus_node_id = mv7_node.map(|n| n.id);

    let mut active_apps = BTreeSet::new();
    for node in &nodes {
        if node.is_active_playback
            && let Some(app) = node.app_name.as_deref()
            && !app.is_empty()
        {
            active_apps.insert(app.to_owned());
        }
    }

    if let Some(rec) = nodes.iter().find(|n| n.is_recording_mic) {
        mic_peak.active = true;
        mic_peak.node_id = Some(rec.id);
        mic_peak.recorder_app = rec.app_name.clone();
    } else {
        mic_peak.active = false;
        mic_peak.dbfs = DBFS_SILENCE;
        mic_peak.normalized = 0.0;
        mic_peak.node_id = None;
        mic_peak.recorder_app = None;
    }

    PipeWireSnapshot {
        available,
        nodes,
        mv7plus_connected,
        mv7plus_node_id,
        active_playback_apps: active_apps.into_iter().collect(),
        mic_peak,
    }
}

struct PipeWireServiceInner {
    snapshot: RwLock<PipeWireSnapshot>,
}

/// Reactive PipeWire node & mic peak monitor service.
#[derive(Clone)]
pub struct PipeWireService {
    inner: Arc<PipeWireServiceInner>,
}

impl PipeWireService {
    /// Creates an offline [`PipeWireService`] without invoking PipeWire tools.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(PipeWireServiceInner {
                snapshot: RwLock::new(PipeWireSnapshot::default()),
            }),
        }
    }

    /// Returns a cloned copy of the latest [`PipeWireSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> PipeWireSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot directly (useful for headless tests).
    pub fn set_snapshot(&self, snapshot: PipeWireSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Updates the live microphone peak dBFS reading (normalized automatically over `-45..-15 dBFS`).
    pub fn update_mic_peak(
        &self,
        dbfs: f64,
        active: bool,
        node_id: Option<u32>,
        recorder_app: Option<String>,
    ) -> MicPeakSnapshot {
        let peak = MicPeakSnapshot {
            active,
            dbfs,
            normalized: if active { normalize_dbfs(dbfs) } else { 0.0 },
            node_id,
            recorder_app,
        };
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mic_peak = peak.clone();
        peak
    }

    /// Starts the async PipeWire node monitor on `rt`. Fails over gracefully to offline state when
    /// `pw-dump` / PipeWire is unavailable.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(PipeWireSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);
        rt.spawn(async move {
            let mut poll_delay = Duration::from_secs(3);
            while running.load(Ordering::Acquire) {
                match query_pw_dump().await {
                    Ok(nodes) => {
                        let current_peak = service.snapshot().mic_peak;
                        let next = build_snapshot_from_nodes(nodes, current_peak, true);
                        let changed = {
                            let mut guard = service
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
                            poll_delay = Duration::from_secs(3);
                            on_change(next);
                        } else {
                            // Back off steady-state `pw-dump` polling to 15s when idle so we avoid
                            // forking and parsing a ~500 KB JSON dump every 3s continuously.
                            poll_delay = (poll_delay * 2).min(Duration::from_secs(15));
                        }
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "PipeWire unavailable; backing off");
                        poll_delay = (poll_delay * 2).min(Duration::from_secs(30));
                    }
                }
                tokio::time::sleep(poll_delay).await;
            }
        })
    }
}

async fn query_pw_dump() -> Result<Vec<PipeWireNode>, ServiceError> {
    let res = process_run(ProcessRunSpec {
        program: "pw-dump".to_owned(),
        args: Vec::new(),
        stdin: None,
        timeout_ms: Some(PW_DUMP_TIMEOUT_MS),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;
    if res.timed_out {
        return Err(ServiceError::Dbus(format!(
            "pw-dump timed out after {PW_DUMP_TIMEOUT_MS}ms"
        )));
    }
    if res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "pw-dump exited with {}",
            res.exit_code
        )));
    }
    parse_pw_dump_json(&res.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_dbfs_over_minus45_to_minus15_range() {
        assert!((normalize_dbfs(-96.0) - 0.0).abs() < 1e-6);
        assert!((normalize_dbfs(-45.0) - 0.0).abs() < 1e-6);
        assert!((normalize_dbfs(-30.0) - 0.5).abs() < 1e-6);
        assert!((normalize_dbfs(-15.0) - 1.0).abs() < 1e-6);
        assert!((normalize_dbfs(0.0) - 1.0).abs() < 1e-6);
        assert!((normalize_dbfs(f64::NAN) - 0.0).abs() < 1e-6);

        // Full-scale sine peak sample (32767) -> ~0 dBFS -> normalized 1.0.
        let loud = 32_767i16.to_le_bytes();
        assert!(pcm_s16le_peak_dbfs(&loud) > -0.1);

        // Silent PCM -> -96 dBFS.
        assert!((pcm_s16le_peak_dbfs(&[0, 0, 0, 0]) - DBFS_SILENCE).abs() < 1e-6);
    }

    #[test]
    fn parses_pw_dump_detecting_mv7plus_playback_and_recorder_mic() {
        let sample = r#"[
          {
            "id": 42,
            "type": "PipeWire:Interface:Node",
            "info": {
              "state": "idle",
              "props": {
                "node.name": "alsa_input.usb-Shure_Inc_Shure_MV7_-00.mono-fallback",
                "node.description": "Shure MV7+ Podcast Microphone",
                "media.class": "Audio/Source"
              }
            }
          },
          {
            "id": 77,
            "type": "PipeWire:Interface:Node",
            "info": {
              "state": "running",
              "props": {
                "node.name": "Spotify",
                "media.class": "Stream/Output/Audio",
                "application.name": "Spotify"
              }
            }
          },
          {
            "id": 99,
            "type": "PipeWire:Interface:Node",
            "info": {
              "state": "running",
              "props": {
                "node.name": "gpu-screen-recorder-mic",
                "media.class": "Stream/Input/Audio",
                "application.process.binary": "gpu-screen-recorder"
              }
            }
          }
        ]"#;

        let nodes = parse_pw_dump_json(sample).expect("parse pw-dump");
        assert_eq!(nodes.len(), 3);
        let snap = build_snapshot_from_nodes(nodes, MicPeakSnapshot::default(), true);
        assert!(snap.available);
        assert!(snap.mv7plus_connected);
        assert_eq!(snap.mv7plus_node_id, Some(42));
        assert_eq!(snap.active_playback_apps, vec!["Spotify".to_owned()]);
        assert!(snap.mic_peak.active);
        assert_eq!(snap.mic_peak.node_id, Some(99));
        assert_eq!(
            snap.mic_peak.recorder_app.as_deref(),
            Some("gpu-screen-recorder")
        );

        // Simulate live mic peak while recording, then recorder stopping -> mic_peak must reset!
        let mut active_peak = snap.mic_peak.clone();
        active_peak.dbfs = -25.0;
        active_peak.normalized = normalize_dbfs(-25.0);
        assert!(active_peak.normalized > 0.5);

        let after_stop_nodes: Vec<PipeWireNode> = snap
            .nodes
            .into_iter()
            .filter(|n| !n.is_recording_mic)
            .collect();
        let after_stop = build_snapshot_from_nodes(after_stop_nodes, active_peak, true);
        assert!(!after_stop.mic_peak.active);
        assert_eq!(after_stop.mic_peak.node_id, None);
        assert_eq!(after_stop.mic_peak.recorder_app, None);
        assert!((after_stop.mic_peak.normalized - 0.0).abs() < 1e-6);
        assert!((after_stop.mic_peak.dbfs - DBFS_SILENCE).abs() < 1e-6);
    }
}
