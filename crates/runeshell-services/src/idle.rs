//! Idle inhibition service coordinating `~/.local/state/omarchy/indicators/stay-awake` with
//! `org.freedesktop.ScreenSaver` D-Bus `Inhibit` / `UnInhibit`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::{Connection, Proxy};

use crate::ServiceError;
use crate::config::write_file_atomic;
use crate::fs_watch::{self, WatchGuard, WatchTarget};

pub const SCREENSAVER_BUS_NAME: &str = "org.freedesktop.ScreenSaver";
pub const SCREENSAVER_OBJECT_PATH: &str = "/org/freedesktop/ScreenSaver";
pub const SCREENSAVER_INTERFACE: &str = "org.freedesktop.ScreenSaver";

/// Reactive idle inhibition state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleSnapshot {
    /// Whether the persistent Omarchy `stay-awake` indicator flag is enabled.
    pub stay_awake: bool,
    /// Number of active session D-Bus `ScreenSaver` inhibit cookies held by this host.
    pub active_inhibitors: u32,
}

impl IdleSnapshot {
    /// Returns `true` when idle/screensaver is inhibited via either the flag or an active cookie.
    #[must_use]
    pub const fn is_inhibited(&self) -> bool {
        self.stay_awake || self.active_inhibitors > 0
    }
}

/// Resolves the default Omarchy stay-awake indicator file path
/// (`~/.local/state/omarchy/indicators/stay-awake`).
#[must_use]
pub fn default_stay_awake_path() -> PathBuf {
    if let Ok(xdg_state) = std::env::var("XDG_STATE_HOME")
        && !xdg_state.trim().is_empty()
    {
        return PathBuf::from(xdg_state).join("omarchy/indicators/stay-awake");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".local/state/omarchy/indicators/stay-awake");
    }
    PathBuf::from("/tmp/runeshell-stay-awake")
}

struct IdleServiceInner {
    flag_path: PathBuf,
    snapshot: RwLock<IdleSnapshot>,
    connection: Mutex<Option<Connection>>,
    cookies: AsyncMutex<Vec<u32>>,
    watcher: Mutex<Option<WatchGuard>>,
}

/// Reactive stay-awake & `org.freedesktop.ScreenSaver` idle inhibitor service.
#[derive(Clone)]
pub struct IdleService {
    inner: Arc<IdleServiceInner>,
}

impl IdleService {
    /// Creates an [`IdleService`] pinned to an explicit `stay-awake` flag path (no D-Bus I/O).
    #[must_use]
    pub fn with_flag_path(flag_path: PathBuf) -> Self {
        let stay_awake = flag_path.exists();
        Self {
            inner: Arc::new(IdleServiceInner {
                flag_path,
                snapshot: RwLock::new(IdleSnapshot {
                    stay_awake,
                    active_inhibitors: 0,
                }),
                connection: Mutex::new(None),
                cookies: AsyncMutex::new(Vec::new()),
                watcher: Mutex::new(None),
            }),
        }
    }

    /// Creates an [`IdleService`] using the default Omarchy indicator flag path.
    #[must_use]
    pub fn offline() -> Self {
        Self::with_flag_path(default_stay_awake_path())
    }

    /// Returns the path of the `stay-awake` flag file.
    #[must_use]
    pub fn flag_path(&self) -> &Path {
        &self.inner.flag_path
    }

    /// Returns a cloned copy of the latest [`IdleSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> IdleSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Re-reads the `stay-awake` flag file from disk and returns `Some(snapshot)` if changed.
    pub fn refresh_from_disk(&self) -> Option<IdleSnapshot> {
        let stay_awake = self.inner.flag_path.exists();
        let mut guard = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.stay_awake != stay_awake {
            guard.stay_awake = stay_awake;
            Some(guard.clone())
        } else {
            None
        }
    }

    /// Enables or disables idle inhibition, syncing the `stay-awake` flag file and (when connected
    /// to session D-Bus) calling `org.freedesktop.ScreenSaver.Inhibit` / `UnInhibit`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if updating the flag file fails.
    pub async fn set_inhibited(&self, enabled: bool) -> Result<IdleSnapshot, ServiceError> {
        if enabled {
            write_file_atomic(&self.inner.flag_path, b"1\n")?;
            self.sync_dbus_inhibit(true).await;
        } else {
            if self.inner.flag_path.exists() {
                fs::remove_file(&self.inner.flag_path)?;
            }
            self.sync_dbus_inhibit(false).await;
        }

        let active_inhibitors =
            u32::try_from(self.inner.cookies.lock().await.len()).unwrap_or(u32::MAX);
        let next = IdleSnapshot {
            stay_awake: enabled,
            active_inhibitors,
        };
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next.clone();
        Ok(next)
    }

    /// Toggles idle inhibition on or off.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if updating the flag file fails.
    pub async fn toggle(&self) -> Result<IdleSnapshot, ServiceError> {
        let currently = self.snapshot().is_inhibited();
        self.set_inhibited(!currently).await
    }

    /// Starts the session D-Bus connection and `inotify` watcher for the `stay-awake` flag file.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        connect_dbus: bool,
        on_change: impl Fn(IdleSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);

        // Start inotify watcher on parent directory of the stay-awake flag.
        let targets = vec![WatchTarget::file(&self.inner.flag_path)];
        let svc_for_watch = self.clone();
        let cb_for_watch = Arc::clone(&on_change);
        let rt_for_watch = rt.clone();
        if let Ok(guard) = fs_watch::spawn_debounced_watcher(
            rt,
            targets,
            fs_watch::DEFAULT_DEBOUNCE,
            Arc::clone(&running),
            move || {
                if let Some(snap) = svc_for_watch.refresh_from_disk() {
                    let want = snap.stay_awake;
                    let svc_sync = svc_for_watch.clone();
                    let cb_sync = Arc::clone(&cb_for_watch);
                    rt_for_watch.spawn(async move {
                        svc_sync.sync_dbus_inhibit(want).await;
                        let count = u32::try_from(svc_sync.inner.cookies.lock().await.len())
                            .unwrap_or(u32::MAX);
                        let updated = {
                            let mut guard = svc_sync
                                .inner
                                .snapshot
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.active_inhibitors = count;
                            guard.clone()
                        };
                        cb_sync(updated);
                    });
                }
            },
        ) {
            *self
                .inner
                .watcher
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(guard);
        }

        rt.spawn(async move {
            if !connect_dbus || !running.load(Ordering::Acquire) {
                return;
            }
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; idle service using flag only");
                    return;
                }
            };
            *service
                .inner
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn);
            if service.snapshot().stay_awake {
                service.sync_dbus_inhibit(true).await;
                let count =
                    u32::try_from(service.inner.cookies.lock().await.len()).unwrap_or(u32::MAX);
                let updated = {
                    let mut guard = service
                        .inner
                        .snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.active_inhibitors = count;
                    guard.clone()
                };
                on_change(updated);
            }
        })
    }

    /// Stops the filesystem watcher and releases any cached session D-Bus connection.
    pub fn stop(&self) {
        self.inner
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    async fn sync_dbus_inhibit(&self, enable: bool) {
        let conn_opt = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(conn) = conn_opt else {
            return;
        };
        let Ok(proxy) = Proxy::new(
            &conn,
            SCREENSAVER_BUS_NAME,
            SCREENSAVER_OBJECT_PATH,
            SCREENSAVER_INTERFACE,
        )
        .await
        else {
            return;
        };

        let mut cookies = self.inner.cookies.lock().await;
        if enable {
            if cookies.is_empty()
                && let Ok(reply) = proxy
                    .call_method("Inhibit", &("runeshell", "Stay Awake enabled"))
                    .await
                && let Ok(cookie) = reply.body().deserialize::<u32>()
            {
                cookies.push(cookie);
            }
        } else {
            for cookie in cookies.drain(..) {
                let _ = proxy.call_method("UnInhibit", &(cookie,)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_stay_awake_flag_cleanly_offline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flag = dir.path().join("indicators/stay-awake");
        let svc = IdleService::with_flag_path(flag.clone());
        assert!(!svc.snapshot().is_inhibited());
        assert!(!flag.exists());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        let on = rt.block_on(svc.set_inhibited(true)).expect("enable");
        assert!(on.stay_awake);
        assert!(on.is_inhibited());
        assert!(flag.exists());

        let off = rt.block_on(svc.toggle()).expect("toggle off");
        assert!(!off.stay_awake);
        assert!(!off.is_inhibited());
        assert!(!flag.exists());

        // External file creation detected by refresh_from_disk.
        write_file_atomic(&flag, b"1\n").expect("external write");
        let refreshed = svc.refresh_from_disk().expect("detected change");
        assert!(refreshed.stay_awake);
    }
}
