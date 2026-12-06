//! MPRIS2 media player service (`org.mpris.MediaPlayer2.*`) over `zbus`.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::zvariant::OwnedValue;
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;

pub const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
pub const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
pub const MPRIS_ROOT_INTERFACE: &str = "org.mpris.MediaPlayer2";
pub const MPRIS_PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";

/// Canonical MPRIS2 `PlaybackStatus`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlaybackStatus {
    Playing,
    Paused,
    #[default]
    Stopped,
}

impl PlaybackStatus {
    /// Parses an MPRIS `PlaybackStatus` string.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "playing" => Self::Playing,
            "paused" => Self::Paused,
            _ => Self::Stopped,
        }
    }

    const fn rank_weight(self) -> u8 {
        match self {
            Self::Playing => 3,
            Self::Paused => 2,
            Self::Stopped => 1,
        }
    }
}

/// Snapshot of a single discovered MPRIS2 media player.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MprisPlayer {
    /// Full D-Bus name (e.g. `org.mpris.MediaPlayer2.spotify`).
    pub bus_name: String,
    /// Short stable identifier derived from `bus_name` (e.g. `spotify`).
    pub key: String,
    /// Human-readable `Identity` property (e.g. `"Spotify"`).
    pub identity: String,
    pub playback_status: PlaybackStatus,
    pub title: String,
    pub artist: String,
    pub album: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub art_url: Option<String>,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_control: bool,
    /// `true` for multiplexer/proxy players such as `playerctld`.
    pub is_proxy: bool,
    /// `true` when matched against a running PipeWire audio playback stream.
    pub has_active_audio_stream: bool,
}

impl MprisPlayer {
    /// Returns `true` if the player exposes at least a non-empty track title or artist.
    #[must_use]
    pub fn has_metadata(&self) -> bool {
        !self.title.trim().is_empty() || !self.artist.trim().is_empty()
    }
}

/// Aggregated MPRIS2 media state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaSnapshot {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<MprisPlayer>,
    pub players: Vec<MprisPlayer>,
}

/// Derives the short player key from an `org.mpris.MediaPlayer2.*` bus name.
#[must_use]
pub fn player_key_from_bus_name(bus_name: &str) -> String {
    bus_name
        .strip_prefix(MPRIS_PREFIX)
        .unwrap_or(bus_name)
        .to_owned()
}

/// Returns `true` if `bus_name` belongs to an MPRIS proxy/multiplexer that should be deprioritized
/// behind real players (e.g. `playerctld`).
#[must_use]
pub fn is_proxy_player(bus_name: &str) -> bool {
    let lower = bus_name.to_ascii_lowercase();
    lower.contains("playerctld") || lower.contains("plasma-browser-integration")
}

/// Returns `true` when `player` matches any active PipeWire playback application name.
#[must_use]
pub fn matches_active_audio_stream(player: &MprisPlayer, active_audio_apps: &[String]) -> bool {
    if active_audio_apps.is_empty() {
        return false;
    }
    let key_base = player
        .key
        .split('.')
        .next()
        .unwrap_or(&player.key)
        .to_ascii_lowercase();
    let ident_lower = player.identity.to_ascii_lowercase();
    active_audio_apps.iter().any(|app| {
        let app_lower = app.trim().to_ascii_lowercase();
        !app_lower.is_empty()
            && (app_lower == key_base
                || app_lower == ident_lower
                || app_lower.contains(&key_base)
                || key_base.contains(&app_lower)
                || (!ident_lower.is_empty()
                    && (app_lower.contains(&ident_lower) || ident_lower.contains(&app_lower))))
    })
}

/// Sorts MPRIS players by priority:
/// 1. Real players ahead of proxies (`playerctld`).
/// 2. Active `Playing` > `Paused` > `Stopped`.
/// 3. Players with an active PipeWire playback stream ahead of silent ones.
/// 4. Players with non-empty metadata (`title` or `artist`).
/// 5. Deterministic tie-breaker by `key`.
#[must_use]
pub fn rank_players(players: &[MprisPlayer], active_audio_apps: &[String]) -> Vec<MprisPlayer> {
    let mut ranked: Vec<MprisPlayer> = players
        .iter()
        .cloned()
        .map(|mut p| {
            p.is_proxy = p.is_proxy || is_proxy_player(&p.bus_name);
            p.has_active_audio_stream =
                p.has_active_audio_stream || matches_active_audio_stream(&p, active_audio_apps);
            p
        })
        .collect();

    ranked.sort_by(|a, b| {
        let a_score = (
            !a.is_proxy,
            a.playback_status.rank_weight(),
            a.has_active_audio_stream,
            a.has_metadata(),
        );
        let b_score = (
            !b.is_proxy,
            b.playback_status.rank_weight(),
            b.has_active_audio_stream,
            b.has_metadata(),
        );
        b_score
            .cmp(&a_score)
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.bus_name.cmp(&b.bus_name))
    });
    ranked
}

/// Selects the active player from a ranked list, honoring manual `selected_key` when still present.
#[must_use]
pub fn choose_active_player(
    ranked: &[MprisPlayer],
    selected_key: Option<&str>,
) -> Option<MprisPlayer> {
    if let Some(wanted) = selected_key
        && let Some(found) = ranked
            .iter()
            .find(|p| p.key == wanted || p.bus_name == wanted)
    {
        return Some(found.clone());
    }
    ranked.first().cloned()
}

struct MediaState {
    available: bool,
    raw_players: BTreeMap<String, MprisPlayer>,
    selected_key: Option<String>,
    active_audio_apps: Vec<String>,
    snapshot: MediaSnapshot,
}

impl MediaState {
    fn new() -> Self {
        Self {
            available: false,
            raw_players: BTreeMap::new(),
            selected_key: None,
            active_audio_apps: Vec::new(),
            snapshot: MediaSnapshot::default(),
        }
    }

    fn rebuild_snapshot(&mut self) -> bool {
        let list: Vec<MprisPlayer> = self.raw_players.values().cloned().collect();
        let ranked = rank_players(&list, &self.active_audio_apps);
        // Clear manual selection if the player vanished.
        if let Some(sel) = self.selected_key.as_deref()
            && !ranked.iter().any(|p| p.key == sel || p.bus_name == sel)
        {
            self.selected_key = None;
        }
        let active = choose_active_player(&ranked, self.selected_key.as_deref());
        let active_key = active.as_ref().map(|p| p.key.clone());
        let next = MediaSnapshot {
            available: self.available,
            active_key,
            active,
            players: ranked,
        };
        if self.snapshot != next {
            self.snapshot = next;
            true
        } else {
            false
        }
    }
}

struct MediaServiceInner {
    state: RwLock<MediaState>,
    connection: AsyncMutex<Option<Connection>>,
}

/// Reactive MPRIS2 service tracking all desktop media players and routing transport commands.
#[derive(Clone)]
pub struct MediaService {
    inner: Arc<MediaServiceInner>,
}

impl MediaService {
    /// Creates an offline [`MediaService`] without connecting to D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(MediaServiceInner {
                state: RwLock::new(MediaState::new()),
                connection: AsyncMutex::new(None),
            }),
        }
    }

    /// Returns a cloned copy of the latest [`MediaSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> MediaSnapshot {
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot
            .clone()
    }

    /// Replaces the tracked players directly (useful for headless tests).
    pub fn set_players(&self, players: Vec<MprisPlayer>, available: bool) -> MediaSnapshot {
        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.available = available;
        guard.raw_players.clear();
        for p in players {
            guard.raw_players.insert(p.bus_name.clone(), p);
        }
        guard.rebuild_snapshot();
        guard.snapshot.clone()
    }

    /// Updates active PipeWire playback app names used to boost actively outputting MPRIS players.
    /// Returns `Some(MediaSnapshot)` if the ranking or active player changed.
    pub fn set_active_audio_apps(&self, apps: Vec<String>) -> Option<MediaSnapshot> {
        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.active_audio_apps == apps {
            return None;
        }
        guard.active_audio_apps = apps;
        if guard.rebuild_snapshot() {
            Some(guard.snapshot.clone())
        } else {
            None
        }
    }

    /// Manually selects a player by `key` or `bus_name`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if no matching player exists.
    pub fn select_player(&self, key: &str) -> Result<MediaSnapshot, ServiceError> {
        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_key = guard
            .snapshot
            .players
            .iter()
            .find(|p| p.key == key || p.bus_name == key)
            .map(|p| p.key.clone())
            .ok_or_else(|| ServiceError::InvalidArgs(format!("unknown MPRIS player: {key}")))?;
        guard.selected_key = Some(target_key);
        guard.rebuild_snapshot();
        Ok(guard.snapshot.clone())
    }

    /// Cycles the manually selected player forward through the ranked player list.
    #[must_use]
    pub fn source_next(&self) -> MediaSnapshot {
        self.cycle_source(1)
    }

    /// Cycles the manually selected player backward through the ranked player list.
    #[must_use]
    pub fn source_previous(&self) -> MediaSnapshot {
        self.cycle_source(-1)
    }

    fn cycle_source(&self, delta: isize) -> MediaSnapshot {
        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let len = guard.snapshot.players.len();
        if len > 1 {
            let current_idx = guard
                .snapshot
                .active_key
                .as_deref()
                .and_then(|k| guard.snapshot.players.iter().position(|p| p.key == k))
                .unwrap_or(0);
            let next_idx = if delta >= 0 {
                (current_idx + 1) % len
            } else {
                (current_idx + len - 1) % len
            };
            guard.selected_key = Some(guard.snapshot.players[next_idx].key.clone());
            guard.rebuild_snapshot();
        }
        guard.snapshot.clone()
    }

    /// Starts the async MPRIS2 discovery and `PropertiesChanged` watcher on the session bus.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(MediaSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; media service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            let dbus = match DBusProxy::new(&conn).await {
                Ok(p) => p,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to create DBusProxy for MPRIS");
                    return;
                }
            };

            // Initial discovery of all org.mpris.MediaPlayer2.* names.
            if let Ok(names) = dbus.list_names().await {
                let mut fetched = Vec::new();
                for name in names {
                    let s = name.as_str();
                    if s.starts_with(MPRIS_PREFIX)
                        && let Some(player) = fetch_mpris_player(&conn, s).await
                    {
                        fetched.push(player);
                    }
                }
                let updated = {
                    let mut guard = service
                        .inner
                        .state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.available = true;
                    guard.raw_players.clear();
                    for p in fetched {
                        guard.raw_players.insert(p.bus_name.clone(), p);
                    }
                    guard.rebuild_snapshot().then(|| guard.snapshot.clone())
                };
                if let Some(snap) = updated {
                    on_change(snap);
                }
            }

            let mut owner_stream = dbus.receive_name_owner_changed().await.ok();

            // Subscribe to all PropertiesChanged signals on /org/mpris/MediaPlayer2.
            let mut props_stream = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.DBus.Properties")
                .and_then(|b| b.member("PropertiesChanged"))
                .and_then(|b| b.path(MPRIS_OBJECT_PATH))
            {
                Ok(builder) => MessageStream::for_match_rule(builder.build(), &conn, Some(64))
                    .await
                    .ok(),
                Err(_) => None,
            };

            while running.load(Ordering::Acquire) {
                if owner_stream.is_none() && props_stream.is_none() {
                    tracing::debug!("all MPRIS D-Bus streams closed; exiting media watcher");
                    break;
                }
                tokio::select! {
                    sig_opt = async {
                        match owner_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(sig) => {
                                if let Ok(args) = sig.args() {
                                    let name = args.name().as_str();
                                    if !name.starts_with(MPRIS_PREFIX) {
                                        continue;
                                    }
                                    let gone = args.new_owner().as_ref().is_none_or(|o| o.is_empty());
                                    if gone {
                                        let updated = {
                                            let mut guard = service
                                                .inner
                                                .state
                                                .write()
                                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                                            guard.raw_players.remove(name);
                                            guard.rebuild_snapshot().then(|| guard.snapshot.clone())
                                        };
                                        if let Some(snap) = updated {
                                            on_change(snap);
                                        }
                                    } else if let Some(player) = fetch_mpris_player(&conn, name).await {
                                        let updated = {
                                            let mut guard = service
                                                .inner
                                                .state
                                                .write()
                                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                                            guard.raw_players.insert(player.bus_name.clone(), player);
                                            guard.rebuild_snapshot().then(|| guard.snapshot.clone())
                                        };
                                        if let Some(snap) = updated {
                                            on_change(snap);
                                        }
                                    }
                                }
                            }
                            None => {
                                tracing::debug!("MPRIS NameOwnerChanged stream closed");
                                owner_stream = None;
                            }
                        }
                    }
                    msg_opt = async {
                        match props_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match msg_opt {
                            Some(Ok(_msg)) => {
                                // Re-query tracked MPRIS players on PropertiesChanged.
                                let bus_names: Vec<String> = service
                                    .inner
                                    .state
                                    .read()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .raw_players
                                    .keys()
                                    .cloned()
                                    .collect();
                                let mut refreshed = Vec::with_capacity(bus_names.len());
                                for bus in bus_names {
                                    if let Some(p) = fetch_mpris_player(&conn, &bus).await {
                                        refreshed.push(p);
                                    }
                                }
                                let updated = {
                                    let mut guard = service
                                        .inner
                                        .state
                                        .write()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    guard.raw_players.clear();
                                    for p in refreshed {
                                        guard.raw_players.insert(p.bus_name.clone(), p);
                                    }
                                    guard.rebuild_snapshot().then(|| guard.snapshot.clone())
                                };
                                if let Some(snap) = updated {
                                    on_change(snap);
                                }
                            }
                            Some(Err(err)) => {
                                tracing::debug!(error = %err, "MPRIS PropertiesChanged stream error");
                            }
                            None => {
                                tracing::debug!("MPRIS PropertiesChanged stream closed");
                                props_stream = None;
                            }
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
        })
    }

    async fn invoke_player_method(&self, method: &str) -> Result<(), ServiceError> {
        let active = self
            .snapshot()
            .active
            .ok_or_else(|| ServiceError::Dbus("no active MPRIS player".to_owned()))?;
        let conn =
            self.inner.connection.lock().await.clone().ok_or_else(|| {
                ServiceError::Dbus("MPRIS session D-Bus not connected".to_owned())
            })?;
        let proxy = Proxy::new(
            &conn,
            active.bus_name,
            MPRIS_OBJECT_PATH,
            MPRIS_PLAYER_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method(method, &())
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Toggles playback (`PlayPause`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn play_pause(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("PlayPause").await
    }

    /// Starts playback (`Play`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn play(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Play").await
    }

    /// Pauses playback (`Pause`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn pause(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Pause").await
    }

    /// Skips to the next track (`Next`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn next(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Next").await
    }

    /// Skips to the previous track (`Previous`) on the active player.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no player is active or D-Bus rejects the call.
    pub async fn previous(&self) -> Result<(), ServiceError> {
        self.invoke_player_method("Previous").await
    }
}

async fn fetch_mpris_player(conn: &Connection, bus_name: &str) -> Option<MprisPlayer> {
    let props_proxy = PropertiesProxy::builder(conn)
        .destination(bus_name.to_owned())
        .ok()?
        .path(MPRIS_OBJECT_PATH)
        .ok()?
        .build()
        .await
        .ok()?;

    let root_iface = zbus::names::InterfaceName::try_from(MPRIS_ROOT_INTERFACE).ok()?;
    let player_iface = zbus::names::InterfaceName::try_from(MPRIS_PLAYER_INTERFACE).ok()?;

    let root_props = props_proxy.get_all(root_iface).await.unwrap_or_default();
    let player_props = props_proxy.get_all(player_iface).await.ok()?;

    let key = player_key_from_bus_name(bus_name);
    let identity = owned_str(&root_props, "Identity").unwrap_or_else(|| key.clone());
    let playback_status = owned_str(&player_props, "PlaybackStatus")
        .map(|s| PlaybackStatus::parse(&s))
        .unwrap_or(PlaybackStatus::Stopped);

    let metadata: HashMap<String, OwnedValue> = player_props
        .get("Metadata")
        .and_then(|v| HashMap::<String, OwnedValue>::try_from(v.clone()).ok())
        .unwrap_or_default();

    let title = owned_str(&metadata, "xesam:title").unwrap_or_default();
    let album = owned_str(&metadata, "xesam:album").unwrap_or_default();
    let art_url = owned_str(&metadata, "mpris:artUrl").filter(|s| !s.is_empty());
    let artist = metadata
        .get("xesam:artist")
        .and_then(|v| Vec::<String>::try_from(v.clone()).ok())
        .map(|list| {
            list.into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .or_else(|| owned_str(&metadata, "xesam:artist"))
        .unwrap_or_default();

    let can_play = owned_bool(&player_props, "CanPlay").unwrap_or(false);
    let can_pause = owned_bool(&player_props, "CanPause").unwrap_or(false);
    let can_go_next = owned_bool(&player_props, "CanGoNext").unwrap_or(false);
    let can_go_previous = owned_bool(&player_props, "CanGoPrevious").unwrap_or(false);
    let can_control = owned_bool(&player_props, "CanControl").unwrap_or(false);

    Some(MprisPlayer {
        bus_name: bus_name.to_owned(),
        key,
        identity,
        playback_status,
        title,
        artist,
        album,
        art_url,
        can_play,
        can_pause,
        can_go_next,
        can_go_previous,
        can_control,
        is_proxy: is_proxy_player(bus_name),
        has_active_audio_stream: false,
    })
}

fn owned_str(map: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    String::try_from(map.get(key)?.clone()).ok()
}

fn owned_bool(map: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    bool::try_from(map.get(key)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_player(
        bus_name: &str,
        identity: &str,
        status: PlaybackStatus,
        title: &str,
    ) -> MprisPlayer {
        MprisPlayer {
            bus_name: bus_name.to_owned(),
            key: player_key_from_bus_name(bus_name),
            identity: identity.to_owned(),
            playback_status: status,
            title: title.to_owned(),
            artist: "Artist".to_owned(),
            album: String::new(),
            art_url: None,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_control: true,
            is_proxy: is_proxy_player(bus_name),
            has_active_audio_stream: false,
        }
    }

    #[test]
    fn ranks_playing_and_audio_stream_players_and_deprioritizes_playerctld() {
        let players = vec![
            mk_player(
                "org.mpris.MediaPlayer2.playerctld",
                "playerctld",
                PlaybackStatus::Playing,
                "Proxy Track",
            ),
            mk_player(
                "org.mpris.MediaPlayer2.chromium.instance1",
                "Chromium",
                PlaybackStatus::Paused,
                "Video",
            ),
            mk_player(
                "org.mpris.MediaPlayer2.spotify",
                "Spotify",
                PlaybackStatus::Playing,
                "Lunares",
            ),
            mk_player(
                "org.mpris.MediaPlayer2.mpv",
                "mpv",
                PlaybackStatus::Playing,
                "Ambient",
            ),
        ];

        let ranked = rank_players(&players, &["mpv".to_owned()]);
        assert_eq!(ranked[0].key, "mpv");
        assert!(ranked[0].has_active_audio_stream);
        assert_eq!(ranked[1].key, "spotify");
        assert_eq!(ranked[2].key, "chromium.instance1");
        assert_eq!(ranked[3].key, "playerctld");
        assert!(ranked[3].is_proxy);
    }

    #[test]
    fn supports_manual_selection_and_source_cycling() {
        let svc = MediaService::offline();
        svc.set_players(
            vec![
                mk_player(
                    "org.mpris.MediaPlayer2.spotify",
                    "Spotify",
                    PlaybackStatus::Playing,
                    "Track A",
                ),
                mk_player(
                    "org.mpris.MediaPlayer2.mpv",
                    "mpv",
                    PlaybackStatus::Paused,
                    "Track B",
                ),
            ],
            true,
        );
        assert_eq!(svc.snapshot().active_key.as_deref(), Some("spotify"));

        let next = svc.source_next();
        assert_eq!(next.active_key.as_deref(), Some("mpv"));

        let prev = svc.source_previous();
        assert_eq!(prev.active_key.as_deref(), Some("spotify"));

        let manual = svc.select_player("mpv").expect("select mpv");
        assert_eq!(manual.active_key.as_deref(), Some("mpv"));
        assert!(svc.select_player("nonexistent").is_err());
    }
}
