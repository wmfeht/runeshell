//! Native in-process Freedesktop `org.freedesktop.Notifications` (spec v1.2) service,
//! safe markup parser, bounded image/icon resolver, rule engine, optional alert chime,
//! and reactive state store.

pub mod dbus;
pub mod images;
pub mod markup;
pub mod rules;
pub mod sound;
pub mod store;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use zbus::Connection;

use crate::ServiceError;
pub use crate::config::{
    NotificationAnchor, NotificationRule, NotificationUrgency, NotificationsConfig,
};
use crate::hyprland::HyprlandClientInfo;

pub use dbus::{
    NOTIFICATIONS_BUS_NAME, NOTIFICATIONS_INTERFACE, NOTIFICATIONS_OBJECT_PATH, ParsedDbusHints,
    SERVER_CAPABILITIES, SPEC_VERSION, notifications_dbus_disabled_by_env, parse_dbus_hints,
    parse_image_data_value,
};
pub use images::{
    MAX_IMAGE_DATA_BYTES, MAX_IMAGE_DATA_DIM, MAX_THUMBNAIL_DIM, NotificationImageData,
    NotificationImageResolver, RawImageData, ResolvedNotificationImages,
    decode_and_downsample_file, fit_dimensions, is_safe_local_file_path,
    validate_and_downsample_image_data, validate_local_image_path,
};
pub use markup::{
    MarkupSpan, ParsedBody, decode_entities_bounded, is_known_browser, parse_body, validate_url,
};
pub use rules::{RuleDecision, RuleMatchContext, evaluate_rules, glob_matches_ci, is_app_muted};
pub use sound::{
    DEFAULT_SOUND_COOLDOWN, DEFAULT_SOUND_NAME, SoundPlayer, SoundRequest,
    resolve_freedesktop_sound_file, validate_sound_file, validate_sound_name,
};
pub use store::{
    ActiveToast, IncomingNotification, InvokeTarget, MAX_ACTION_PAIRS, MAX_APP_NAME_BYTES,
    MAX_BODY_BYTES, MAX_LIVE_TOASTS, MAX_OMARCHY_ACTION_LABEL_BYTES, MAX_OMARCHY_ACTIONS,
    MAX_OMARCHY_ARG_BYTES, MAX_OMARCHY_ARGV_LEN, MAX_OMARCHY_GLYPH_BYTES,
    MAX_OMARCHY_HINT_JSON_BYTES, MAX_SUMMARY_BYTES, NotificationAction, NotificationCloseReason,
    NotificationOverlayHint, NotificationPaths, NotificationRecord, NotificationSnapshot,
    NotificationStore, NotifyOutcome, PersistenceBatch, parse_omarchy_actions,
    parse_omarchy_exec_argv, truncate_utf8, validate_exec_argv, validate_omarchy_glyph,
};

const PERSIST_DEBOUNCE: Duration = Duration::from_secs(2);

type Subscriber = Arc<dyn Fn(&NotificationSnapshot) + Send + Sync>;

/// Spawns a validated direct-exec `argv` (from `omarchy-exec-argv` or `omarchy-actions`) without
/// invoking a shell (`sh -c`), reaping the child process in a detached thread so long-lived
/// `runeshell` never leaks zombie processes.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `argv` fails strict structural validation, or
/// [`ServiceError::Io`] if process spawning fails.
pub fn spawn_validated_argv(argv: &[String]) -> Result<(), ServiceError> {
    let valid = validate_exec_argv(argv).ok_or_else(|| {
        ServiceError::InvalidArgs("invalid omarchy exec argv (rejected by validator)".to_owned())
    })?;
    let mut cmd = Command::new(&valid[0]);
    if valid.len() > 1 {
        cmd.args(&valid[1..]);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _ = std::thread::Builder::new()
        .name("runeshell-notif-reap".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// Resolves the best matching Hyprland client window address for a notification invoke target.
///
/// Matching precedence:
/// 1. Exact `sender_pid` (`client.pid == sender_pid`)
/// 2. `desktop_entry` matched case-insensitively against `initial_class` / `class` (including
///    reverse-DNS last-segment matching such as `org.mozilla.firefox` ↔ `firefox`)
/// 3. `app_name` matched case-insensitively against `initial_class` / `class`
#[must_use]
pub fn match_notification_window_address(
    clients: &[HyprlandClientInfo],
    sender_pid: Option<u32>,
    desktop_entry: Option<&str>,
    app_name: &str,
) -> Option<String> {
    let candidates: Vec<&HyprlandClientInfo> = clients
        .iter()
        .filter(|c| c.mapped && !c.hidden && !c.address.is_empty())
        .collect();
    if candidates.is_empty() {
        return None;
    }

    // 1. Exact sender PID match.
    if let Some(pid) = sender_pid
        && pid > 0
        && let Ok(pid_i32) = i32::try_from(pid)
        && let Some(found) = candidates.iter().find(|c| c.pid == pid_i32)
    {
        return Some(found.address.clone());
    }

    // 2. desktop-entry match against initialClass / class.
    if let Some(raw_entry) = desktop_entry {
        let trimmed = raw_entry.trim();
        let stripped = trimmed
            .strip_suffix(".desktop")
            .unwrap_or(trimmed)
            .trim()
            .to_ascii_lowercase();
        if !stripped.is_empty() {
            if let Some(found) = find_client_by_class(&candidates, &stripped) {
                return Some(found.address.clone());
            }
            if let Some(last_seg) = stripped.rsplit('.').next()
                && last_seg != stripped
                && !last_seg.is_empty()
                && let Some(found) = find_client_by_class(&candidates, last_seg)
            {
                return Some(found.address.clone());
            }
        }
    }

    // 3. app_name match against initialClass / class.
    let app_lower = app_name.trim().to_ascii_lowercase();
    if !app_lower.is_empty() {
        if let Some(found) = find_client_by_class(&candidates, &app_lower) {
            return Some(found.address.clone());
        }
        let hyphenated = app_lower.replace(' ', "-");
        if hyphenated != app_lower
            && let Some(found) = find_client_by_class(&candidates, &hyphenated)
        {
            return Some(found.address.clone());
        }
    }

    None
}

fn find_client_by_class<'a>(
    candidates: &[&'a HyprlandClientInfo],
    needle_lower: &str,
) -> Option<&'a HyprlandClientInfo> {
    candidates
        .iter()
        .copied()
        .find(|c| {
            c.initial_class.eq_ignore_ascii_case(needle_lower)
                || c.class.eq_ignore_ascii_case(needle_lower)
        })
        .or_else(|| {
            candidates.iter().copied().find(|c| {
                c.initial_class
                    .rsplit('.')
                    .next()
                    .is_some_and(|seg| seg.eq_ignore_ascii_case(needle_lower))
                    || c.class
                        .rsplit('.')
                        .next()
                        .is_some_and(|seg| seg.eq_ignore_ascii_case(needle_lower))
            })
        })
}

struct NotificationServiceInner {
    store: Mutex<NotificationStore>,
    resolver: NotificationImageResolver,
    sound: SoundPlayer,
    subscribers: Mutex<Vec<Subscriber>>,
    connection: Mutex<Option<Connection>>,
    rt_handle: Mutex<Option<tokio::runtime::Handle>>,
    timer_wakeup: Notify,
    persist_wakeup: Notify,
}

impl NotificationServiceInner {
    fn emit_snapshot(&self, snap: &NotificationSnapshot) {
        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in listeners {
            cb(snap);
        }
    }

    fn current_connection(&self) -> Option<Connection> {
        self.connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn spawn_emit_closed(&self, ids: Vec<u32>, reason: NotificationCloseReason) {
        if ids.is_empty() {
            return;
        }
        let Some(conn) = self.current_connection() else {
            return;
        };
        let Some(rt) = self
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        rt.spawn(async move {
            for id in ids {
                dbus::emit_notification_closed(&conn, id, reason).await;
            }
        });
    }

    fn spawn_emit_action(
        &self,
        id: u32,
        action_key: String,
        activation_token: Option<String>,
        dismissed_toast: bool,
    ) {
        let Some(conn) = self.current_connection() else {
            return;
        };
        let Some(rt) = self
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        rt.spawn(async move {
            dbus::emit_action_invoked(&conn, id, &action_key, activation_token.as_deref()).await;
            if dismissed_toast {
                dbus::emit_notification_closed(&conn, id, NotificationCloseReason::DismissedByUser)
                    .await;
            }
        });
    }
}

/// Reactive in-process Freedesktop `org.freedesktop.Notifications` service.
#[derive(Clone)]
pub struct NotificationService {
    inner: Arc<NotificationServiceInner>,
}

impl NotificationService {
    /// Creates a live-configured [`NotificationService`] using default XDG state paths, live XDG
    /// icon lookup, and the system alert chime helper. Does **not** touch session D-Bus until
    /// [`Self::start`] is called.
    #[must_use]
    pub fn new(config: NotificationsConfig) -> Self {
        Self::from_parts(
            config,
            NotificationPaths::default_live(),
            NotificationImageResolver::new(),
            SoundPlayer::system(),
        )
    }

    /// Creates an isolated offline [`NotificationService`] pinned to `state_dir` that never
    /// touches live session D-Bus, host state files, or external sound helpers.
    #[must_use]
    pub fn offline(config: NotificationsConfig, state_dir: impl Into<PathBuf>) -> Self {
        let root = state_dir.into();
        let paths = NotificationPaths::from_dir(&root);
        let resolver = NotificationImageResolver::with_roots_and_cache(
            Vec::new(),
            Some(Vec::new()),
            root.join("ephemeral-images"),
        );
        Self::from_parts(config, paths, resolver, SoundPlayer::disabled())
    }

    /// Creates an offline [`NotificationService`] with explicit paths, icon resolver, and sound
    /// player (for deterministic unit tests).
    #[must_use]
    pub fn offline_with_deps(
        config: NotificationsConfig,
        paths: NotificationPaths,
        resolver: NotificationImageResolver,
        sound: SoundPlayer,
    ) -> Self {
        Self::from_parts(config, paths, resolver, sound)
    }

    fn from_parts(
        config: NotificationsConfig,
        paths: NotificationPaths,
        resolver: NotificationImageResolver,
        sound: SoundPlayer,
    ) -> Self {
        let store = NotificationStore::new(config, paths);
        Self {
            inner: Arc::new(NotificationServiceInner {
                store: Mutex::new(store),
                resolver,
                sound,
                subscribers: Mutex::new(Vec::new()),
                connection: Mutex::new(None),
                rt_handle: Mutex::new(None),
                timer_wakeup: Notify::new(),
                persist_wakeup: Notify::new(),
            }),
        }
    }

    /// Returns a cloned snapshot of current notification state, active toasts, and history.
    #[must_use]
    pub fn snapshot(&self) -> NotificationSnapshot {
        self.inner
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    /// Registers a reactive listener invoked whenever notification state changes.
    pub fn subscribe(&self, callback: impl Fn(&NotificationSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    pub(crate) fn set_connection(&self, conn: Option<Connection>) {
        *self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = conn;
    }

    pub(crate) fn set_dbus_ownership(&self, owned: bool, owner_name: Option<String>) {
        let next = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store
                .set_dbus_ownership(owned, owner_name)
                .then(|| store.snapshot())
        };
        if let Some(snap) = next {
            self.inner.emit_snapshot(&snap);
        }
    }

    /// Starts the session D-Bus `org.freedesktop.Notifications` host, the event-driven expiry
    /// scheduler (zero idle polling when 0 expiring toasts are live), and the debounced atomic
    /// persistence worker on `rt`.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        self.start_inner(rt, running, None)
    }

    /// Starts the notification daemon on an explicit `zbus::Connection` (for isolated bus tests).
    pub fn start_on_connection(
        &self,
        conn: Connection,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        self.start_inner(rt, running, Some(conn))
    }

    fn start_inner(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        explicit_conn: Option<Connection>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        *self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rt.clone());

        let mut handles = Vec::with_capacity(3);

        // 1. D-Bus org.freedesktop.Notifications v1.2 server + NameOwnerChanged handover.
        {
            let svc = self.clone();
            let run = Arc::clone(&running);
            handles.push(rt.spawn(async move {
                dbus::run_dbus_server(svc, run, explicit_conn).await;
            }));
        }

        // 2. Event-driven expiry scheduler (sleeps indefinitely on Notify when 0 expiring toasts).
        {
            let svc = self.clone();
            let run = Arc::clone(&running);
            handles.push(rt.spawn(async move {
                while run.load(Ordering::Acquire) {
                    let next_deadline = svc.next_expiry_deadline();
                    match next_deadline {
                        None => {
                            svc.inner.timer_wakeup.notified().await;
                        }
                        Some(deadline) => {
                            tokio::select! {
                                () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                                    let _ = svc.expire_due_at(Instant::now());
                                }
                                () = svc.inner.timer_wakeup.notified() => {}
                            }
                        }
                    }
                }
            }));
        }

        // 3. Debounced atomic persistence writer (2s coalesce; zero polling when clean;
        //    serializes under lock and runs atomic write + fsync on Tokio's blocking pool).
        {
            let svc = self.clone();
            let run = Arc::clone(&running);
            handles.push(rt.spawn(async move {
                while run.load(Ordering::Acquire) {
                    svc.inner.persist_wakeup.notified().await;
                    if !run.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(PERSIST_DEBOUNCE).await;
                    if let Err(err) = svc.flush_persistence_async().await {
                        tracing::warn!(
                            error = %err,
                            "failed to persist notification state/history"
                        );
                    }
                }
            }));
        }

        handles
    }

    /// Stops background waiters and flushes any dirty state/history atomically to disk.
    pub fn stop(&self) {
        self.inner.timer_wakeup.notify_waiters();
        self.inner.persist_wakeup.notify_waiters();
        self.set_connection(None);
        if let Err(err) = self.flush_persistence() {
            tracing::debug!(error = %err, "failed to flush notification persistence on stop");
        }
    }

    /// Ingests an incoming notification at the current monotonic instant.
    pub fn ingest(&self, incoming: IncomingNotification) -> NotifyOutcome {
        self.ingest_at(incoming, Instant::now())
    }

    /// Ingests an incoming notification using an explicit monotonic timestamp `now` (ideal for
    /// deterministic expiry and sound rate-limit tests).
    pub fn ingest_at(&self, incoming: IncomingNotification, now: Instant) -> NotifyOutcome {
        let (outcome, snap, sound_enabled, dirty) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let outcome = store.ingest(incoming, &self.inner.resolver, now);
            let snap = (!outcome.ignored).then(|| store.snapshot());
            let sound_enabled = snap.as_ref().is_some_and(|s| s.config.sound_enabled);
            let dirty = store.has_pending_persistence();
            (outcome, snap, sound_enabled, dirty)
        };

        if outcome.should_play_sound {
            self.inner.sound.maybe_play(
                sound_enabled,
                false,
                outcome.sound_name.as_deref(),
                outcome.sound_file.as_deref(),
                now,
            );
        }

        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            if dirty {
                self.inner.persist_wakeup.notify_one();
            }
            self.inner.emit_snapshot(&s);
        }
        outcome
    }

    /// Handles `org.freedesktop.Notifications.CloseNotification(id)`.
    pub fn close_by_call(&self, id: u32) -> bool {
        let next = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.remove_active(id).then(|| store.snapshot())
        };
        if let Some(snap) = next {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&snap);
            true
        } else {
            false
        }
    }

    /// Dismisses a single active toast by `id` (emitting `NotificationClosed(DismissedByUser)`).
    pub fn dismiss(&self, id: u32) -> bool {
        let next = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.remove_active(id).then(|| store.snapshot())
        };
        if let Some(snap) = next {
            self.inner.timer_wakeup.notify_one();
            self.inner
                .spawn_emit_closed(vec![id], NotificationCloseReason::DismissedByUser);
            self.inner.emit_snapshot(&snap);
            true
        } else {
            false
        }
    }

    /// Dismisses the newest active toast and returns its ID if one existed.
    pub fn dismiss_newest(&self) -> Option<u32> {
        let (id, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let id = store.dismiss_newest()?;
            (id, store.snapshot())
        };
        self.inner.timer_wakeup.notify_one();
        self.inner
            .spawn_emit_closed(vec![id], NotificationCloseReason::DismissedByUser);
        self.inner.emit_snapshot(&snap);
        Some(id)
    }

    /// Dismisses every active toast whose summary matches `query` (case-insensitive substring).
    pub fn dismiss_by_summary(&self, query: &str) -> Vec<u32> {
        let (ids, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids = store.dismiss_by_summary(query);
            let snap = (!ids.is_empty()).then(|| store.snapshot());
            (ids, snap)
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner
                .spawn_emit_closed(ids.clone(), NotificationCloseReason::DismissedByUser);
            self.inner.emit_snapshot(&s);
        }
        ids
    }

    /// Dismisses all active toasts and returns their IDs.
    pub fn dismiss_all(&self) -> Vec<u32> {
        let (ids, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids = store.dismiss_all();
            let snap = (!ids.is_empty()).then(|| store.snapshot());
            (ids, snap)
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner
                .spawn_emit_closed(ids.clone(), NotificationCloseReason::DismissedByUser);
            self.inner.emit_snapshot(&s);
        }
        ids
    }

    /// Invokes the default action for `id` (or the newest active toast if `None`), emitting
    /// `ActivationToken` + `ActionInvoked` (and `NotificationClosed` unless `resident`).
    pub fn invoke(&self, id: Option<u32>, activation_token: Option<&str>) -> Option<InvokeTarget> {
        let (target, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let target = store.invoke(id)?;
            let snap = target.dismissed_toast.then(|| store.snapshot());
            (target, snap)
        };
        self.dispatch_invoke_signals(&target, activation_token);
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
        Some(target)
    }

    /// Invokes a named action key or 0-based action index for notification `id`.
    pub fn invoke_action(
        &self,
        id: u32,
        key_or_index: &str,
        activation_token: Option<&str>,
    ) -> Option<InvokeTarget> {
        let (target, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let target = store.invoke_action(id, key_or_index)?;
            let snap = target.dismissed_toast.then(|| store.snapshot());
            (target, snap)
        };
        self.dispatch_invoke_signals(&target, activation_token);
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
        Some(target)
    }

    fn dispatch_invoke_signals(&self, target: &InvokeTarget, activation_token: Option<&str>) {
        if let Some(ref key) = target.dbus_action_key {
            self.inner.spawn_emit_action(
                target.id,
                key.clone(),
                activation_token.map(str::to_owned),
                target.dismissed_toast,
            );
        } else if target.dismissed_toast {
            self.inner
                .spawn_emit_closed(vec![target.id], NotificationCloseReason::DismissedByUser);
        }
    }

    /// Pauses active expiry countdowns (when `config.pause_on_hover` is enabled).
    pub fn pause_timers(&self) {
        self.pause_timers_at(Instant::now());
    }

    /// Pauses active expiry countdowns at an explicit monotonic instant `now`.
    pub fn pause_timers_at(&self, now: Instant) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.pause_timers(now).then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
    }

    /// Resumes paused expiry countdowns.
    pub fn resume_timers(&self) {
        self.resume_timers_at(Instant::now());
    }

    /// Resumes paused expiry countdowns at an explicit monotonic instant `now`.
    pub fn resume_timers_at(&self, now: Instant) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.resume_timers(now).then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
    }

    /// Returns the earliest expiry deadline across live toasts (`None` when idle or paused).
    #[must_use]
    pub fn next_expiry_deadline(&self) -> Option<Instant> {
        self.inner
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next_expiry_deadline()
    }

    /// Expires all active toasts whose deadline is `<= now`, emitting `NotificationClosed(Expired)`.
    pub fn expire_due_at(&self, now: Instant) -> Vec<u32> {
        let (expired, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let expired = store.expire_due(now);
            let snap = (!expired.is_empty()).then(|| store.snapshot());
            (expired, snap)
        };
        if let Some(s) = snap {
            self.inner
                .spawn_emit_closed(expired.clone(), NotificationCloseReason::Expired);
            self.inner.emit_snapshot(&s);
        }
        expired
    }

    /// Clears Notification Center history and resets `unread_count` to `0`.
    pub fn clear_history(&self) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.clear_history().then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.persist_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
    }

    /// Removes a single history entry by `id`.
    pub fn remove_history(&self, id: u32) -> bool {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.remove_history(id).then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.persist_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
            true
        } else {
            false
        }
    }

    /// Marks all history items read and resets `unread_count` to `0`.
    pub fn mark_all_read(&self) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.mark_all_read().then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.persist_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
    }

    /// Sets Do Not Disturb mode, persists state atomically, and notifies subscribers.
    pub fn set_dnd(&self, enabled: bool) -> bool {
        let (dnd, snap, dirty) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = store.is_dnd();
            let next = store.set_dnd(enabled);
            let dirty = store.has_pending_persistence();
            let snap = (prev != next).then(|| store.snapshot());
            (next, snap, dirty)
        };
        if let Some(s) = snap {
            if dirty {
                let _ = self.flush_persistence();
            }
            self.inner.emit_snapshot(&s);
        }
        dnd
    }

    /// Toggles Do Not Disturb mode and returns the new value.
    pub fn toggle_dnd(&self) -> bool {
        let next_want = !self.is_dnd();
        self.set_dnd(next_want)
    }

    /// Returns whether Do Not Disturb is currently enabled.
    #[must_use]
    pub fn is_dnd(&self) -> bool {
        self.inner
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_dnd()
    }

    /// Mutes or unmutes notifications from `app_name` at runtime.
    pub fn set_app_muted(&self, app_name: &str, muted: bool) -> bool {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store
                .set_app_muted(app_name, muted)
                .then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.emit_snapshot(&s);
            true
        } else {
            false
        }
    }

    /// Updates fullscreen quiet state from Hyprland's focused monitor state.
    pub fn set_fullscreen_active(&self, active: bool) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store
                .set_fullscreen_active(active)
                .then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.emit_snapshot(&s);
        }
    }

    /// Applies updated [`NotificationsConfig`] from live `shell.json` reload.
    pub fn update_config(&self, config: NotificationsConfig) {
        let (snap, dirty) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = store.update_config(config);
            let dirty = store.has_pending_persistence();
            (changed.then(|| store.snapshot()), dirty)
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            if dirty {
                self.inner.persist_wakeup.notify_one();
            }
            self.inner.emit_snapshot(&s);
        }
    }

    /// Invalidates the bounded XDG icon lookup cache (call on theme reload).
    pub fn invalidate_icon_cache(&self) {
        self.inner.resolver.invalidate_icon_cache();
    }

    /// Injects a sample test notification into the service (works both online and offline).
    pub fn send_test(&self) -> u32 {
        let outcome = self.ingest(IncomingNotification {
            app_name: "RuneShell".to_owned(),
            app_icon: "preferences-desktop-notification-bell".to_owned(),
            summary: "RuneShell Notification Test".to_owned(),
            body: "Native <b>Strata</b> notifications are active.".to_owned(),
            actions: vec!["default".to_owned(), "Open".to_owned()],
            expire_timeout: -1,
            urgency: NotificationUrgency::Normal,
            desktop_entry: Some("runeshell".to_owned()),
            category: Some("omarchy-action".to_owned()),
            ..IncomingNotification::default()
        });
        outcome.id
    }

    /// Serializes dirty state/history under the store lock, drops the lock immediately, and writes
    /// atomically (`0600` + `fsync`) outside the mutex.
    ///
    /// # Errors
    /// Returns [`ServiceError`] on serialization or I/O failure.
    pub fn flush_persistence(&self) -> Result<(), ServiceError> {
        let batch = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.take_dirty_persistence()?
        };
        if batch.is_empty() {
            return Ok(());
        }
        let (had_state, had_history) = batch.dirty_flags();
        if let Err(err) = batch.write_atomic() {
            self.inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .restore_dirty_persistence(had_state, had_history);
            return Err(err);
        }
        Ok(())
    }

    /// Async counterpart to [`Self::flush_persistence`] that offloads atomic disk writes and
    /// `fsync` to Tokio's blocking pool so async worker threads are never stalled.
    ///
    /// # Errors
    /// Returns [`ServiceError`] on serialization or I/O failure.
    pub async fn flush_persistence_async(&self) -> Result<(), ServiceError> {
        let batch = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.take_dirty_persistence()?
        };
        if batch.is_empty() {
            return Ok(());
        }
        let (had_state, had_history) = batch.dirty_flags();
        let write_result = tokio::task::spawn_blocking(move || batch.write_atomic()).await;
        match write_result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => {
                self.inner
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .restore_dirty_persistence(had_state, had_history);
                Err(err)
            }
            Err(join_err) => {
                self.inner
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .restore_dirty_persistence(had_state, had_history);
                Err(ServiceError::Io(std::io::Error::other(format!(
                    "persistence blocking task failed: {join_err}"
                ))))
            }
        }
    }
}
