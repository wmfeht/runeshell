//! Reactive system and compositor services backing `runeshell` surfaces.

pub mod clock;
pub mod hokum;
pub mod hyprland;
pub mod launcher;
pub mod theme;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use thiserror::Error;

pub use clock::ClockSnapshot;
pub use hokum::{HokumClient, HokumSection, HokumSnapshot};
pub use hyprland::{
    HyprlandClient, HyprlandMonitor, HyprlandSnapshot, HyprlandWindow, HyprlandWorkspace,
};
pub use launcher::{LauncherClient, LauncherSnapshot};
pub use theme::{LiveOmarchyDisk, ShellTheme, ThemeSource};

const THEME_POLL_INTERVAL: Duration = Duration::from_millis(400);
const CLOCK_TICK_INTERVAL: Duration = Duration::from_millis(500);

/// Errors returned by service operations.
#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("Hyprland IPC is unavailable in this session")]
    HyprlandUnavailable,
    #[error("Hyprland socket I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Hyprland returned an unexpected reply: {0}")]
    HyprlandReply(String),
    #[error("startmenu-concept launcher is unavailable")]
    LauncherUnavailable,
    #[error("launcher returned an error: {0}")]
    LauncherReply(String),
    #[error("Hokum binary is unavailable")]
    HokumUnavailable,
    #[error("Hokum command failed: {0}")]
    HokumReply(String),
}

/// Immutable reactive state snapshot shared across all mounted shell surfaces.
#[derive(Clone, Debug)]
pub struct ShellSnapshot {
    pub hyprland: HyprlandSnapshot,
    pub clock: ClockSnapshot,
    pub launcher: LauncherSnapshot,
    pub hokum: HokumSnapshot,
    pub theme: ShellTheme,
    pub theme_source: ThemeSource,
    pub revision: u64,
}

impl ShellSnapshot {
    /// Captures a fresh initial snapshot from the live environment (or demo fallback if outside
    /// Hyprland).
    #[must_use]
    pub fn capture(theme_source: ThemeSource, demo_if_disconnected: bool) -> Self {
        let hyprland = match HyprlandClient::discover() {
            Some(client) => client.snapshot(),
            None if demo_if_disconnected => HyprlandSnapshot::preview_demo(),
            None => HyprlandSnapshot::disconnected(),
        };
        let launcher = LauncherClient::discover().snapshot();
        let hokum = HokumClient::discover().snapshot();
        let theme = ShellTheme::load(&theme_source);
        Self {
            hyprland,
            clock: ClockSnapshot::now(),
            launcher,
            hokum,
            theme,
            theme_source,
            revision: 1,
        }
    }
}

type Subscriber = Arc<dyn Fn(&ShellSnapshot) + Send + Sync>;

/// Thread-safe reactive service bus coordinating Hyprland IPC, launcher IPC, Hokum D-Bus
/// notifications/control center, local clock, and live theming.
#[derive(Clone)]
pub struct ServiceHub {
    state: Arc<RwLock<ShellSnapshot>>,
    subscribers: Arc<Mutex<Vec<Subscriber>>>,
    hyprland: Option<HyprlandClient>,
    launcher: LauncherClient,
    hokum: HokumClient,
    running: Arc<AtomicBool>,
}

impl ServiceHub {
    /// Creates a new [`ServiceHub`] capturing initial compositor, launcher, Hokum, clock, and theme state.
    #[must_use]
    pub fn new(theme_source: ThemeSource, demo_if_disconnected: bool) -> Self {
        let hyprland = HyprlandClient::discover();
        let launcher = LauncherClient::discover();
        let hokum = HokumClient::discover();
        let initial = ShellSnapshot::capture(theme_source, demo_if_disconnected);
        Self {
            state: Arc::new(RwLock::new(initial)),
            subscribers: Arc::new(Mutex::new(Vec::new())),
            hyprland,
            launcher,
            hokum,
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Returns a cloned copy of the latest [`ShellSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> ShellSnapshot {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Registers a reactive listener invoked whenever any service updates the snapshot.
    pub fn subscribe(&self, listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static) {
        self.subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(listener));
    }

    /// Starts background service workers (Hyprland `.socket2.sock` stream, clock ticker, live
    /// Omarchy theme watcher). Safe to call once; subsequent calls are no-ops.
    pub fn start(&self) {
        if self.running.swap(true, Ordering::AcqRel) {
            return;
        }

        // 1. Live Hyprland event stream (.socket2.sock)
        if let Some(client) = self.hyprland.clone() {
            let hub = self.clone();
            client.spawn_event_listener(Arc::clone(&self.running), move || {
                hub.refresh_hyprland();
            });
        }

        // 2. Wall-clock ticker
        {
            let hub = self.clone();
            let running = Arc::clone(&self.running);
            thread::Builder::new()
                .name("runeshell-clock".to_owned())
                .spawn(move || {
                    while running.load(Ordering::Acquire) {
                        thread::sleep(CLOCK_TICK_INTERVAL);
                        if !running.load(Ordering::Acquire) {
                            break;
                        }
                        hub.refresh_clock();
                    }
                })
                .ok();
        }

        // 3. Omarchy live theme watcher
        {
            let hub = self.clone();
            let running = Arc::clone(&self.running);
            thread::Builder::new()
                .name("runeshell-theme".to_owned())
                .spawn(move || {
                    let mut last_disk = LiveOmarchyDisk::read_live();
                    while running.load(Ordering::Acquire) {
                        thread::sleep(THEME_POLL_INTERVAL);
                        if !running.load(Ordering::Acquire) {
                            break;
                        }
                        let current_disk = LiveOmarchyDisk::read_live();
                        if current_disk != last_disk {
                            last_disk = current_disk;
                            let is_live =
                                matches!(hub.snapshot().theme_source, ThemeSource::OmarchyLive);
                            if is_live {
                                hub.reload_theme();
                            }
                        }
                    }
                })
                .ok();
        }

        // 4. Launcher readiness watcher (catches omarchy-startmenu daemon once prewarmed)
        {
            let hub = self.clone();
            let running = Arc::clone(&self.running);
            thread::Builder::new()
                .name("runeshell-launcher-watch".to_owned())
                .spawn(move || {
                    while running.load(Ordering::Acquire) {
                        hub.refresh_launcher();
                        let delay = if hub.snapshot().launcher.daemon_ready {
                            Duration::from_secs(3)
                        } else {
                            Duration::from_millis(500)
                        };
                        thread::sleep(delay);
                    }
                })
                .ok();
        }

        // 5. Hokum DND live watcher (`hokum dnd --json --watch`) & initial theme sync
        if let Err(err) = self.hokum.sync_theme(&self.snapshot().theme) {
            tracing::warn!(error = %err, "failed to sync initial Hokum theme");
        }
        {
            let hub = self.clone();
            self.hokum
                .spawn_dnd_watcher(Arc::clone(&self.running), move |next| {
                    hub.mutate_and_notify(|snap| {
                        if snap.hokum != next {
                            snap.hokum = next;
                            true
                        } else {
                            false
                        }
                    });
                });
        }
    }

    /// Signals background service threads to terminate.
    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
    }

    /// Re-queries Hyprland state and broadcasts if changed.
    pub fn refresh_hyprland(&self) {
        let Some(client) = &self.hyprland else {
            return;
        };
        let next = client.snapshot();
        self.mutate_and_notify(|snap| {
            if snap.hyprland != next {
                snap.hyprland = next;
                true
            } else {
                false
            }
        });
    }

    /// Updates the local clock and broadcasts if the formatted time changed.
    pub fn refresh_clock(&self) {
        let next = ClockSnapshot::now();
        self.mutate_and_notify(|snap| {
            if snap.clock != next {
                snap.clock = next;
                true
            } else {
                false
            }
        });
    }

    /// Reloads the active theme from its current [`ThemeSource`].
    pub fn reload_theme(&self) {
        let source = self.snapshot().theme_source;
        let next = ShellTheme::load(&source);
        if let Err(err) = self.hokum.sync_theme(&next) {
            tracing::warn!(error = %err, "failed to sync Hokum theme on reload");
        }
        self.mutate_and_notify(|snap| {
            snap.theme = next;
            true
        });
    }

    /// Switches to a new [`ThemeSource`] and broadcasts immediately across all surfaces.
    pub fn set_theme_source(&self, source: ThemeSource) {
        let next = ShellTheme::load(&source);
        if let Err(err) = self.hokum.sync_theme(&next) {
            tracing::warn!(error = %err, "failed to sync Hokum theme on switch");
        }
        self.mutate_and_notify(|snap| {
            snap.theme_source = source;
            snap.theme = next;
            true
        });
    }

    /// Cycles to the next theme source (`OmarchyLive` -> bundled Strata themes -> `OmarchyLive`).
    pub fn cycle_theme(&self) -> ThemeSource {
        let current = self.snapshot().theme_source;
        let next = theme::next_theme_source(&current);
        self.set_theme_source(next.clone());
        next
    }

    /// Switches the active Hyprland workspace (or updates preview state when disconnected).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland rejects the workspace dispatch.
    pub fn switch_workspace(&self, workspace_id: i32) -> Result<(), ServiceError> {
        if let Some(client) = &self.hyprland {
            client.dispatch_workspace(workspace_id)?;
            self.refresh_hyprland();
            return Ok(());
        }
        // Preview/demo fallback so the interactive workspace strip works standalone too.
        self.mutate_and_notify(|snap| {
            if snap.hyprland.active_workspace_id == workspace_id {
                return false;
            }
            snap.hyprland.active_workspace_id = workspace_id;
            if let Some(mon) = snap.hyprland.monitors.first_mut() {
                mon.active_workspace_id = workspace_id;
            }
            snap.hyprland.active_window = Some(HyprlandWindow {
                address: format!("0xdemo{workspace_id}"),
                class: "runeshell-preview".to_owned(),
                title: format!("Workspace {workspace_id} — Preview Mode"),
                workspace_id,
            });
            true
        });
        Ok(())
    }

    /// Executes a command via Hyprland `dispatch exec` (or directly via `sh -c` in preview mode).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if spawning fails.
    pub fn spawn_command(&self, command: &str) -> Result<(), ServiceError> {
        if let Some(client) = &self.hyprland {
            client.dispatch_exec(command)
        } else {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(command)
                .spawn()?;
            Ok(())
        }
    }

    /// Reloads the live Hyprland configuration when connected.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hyprland is unavailable or rejects the reload.
    pub fn reload_hyprland(&self) -> Result<(), ServiceError> {
        let client = self
            .hyprland
            .as_ref()
            .ok_or(ServiceError::HyprlandUnavailable)?;
        client.reload()
    }

    /// Refreshes the `omarchy-startmenu` launcher daemon availability snapshot.
    pub fn refresh_launcher(&self) {
        let next = self.launcher.snapshot();
        self.mutate_and_notify(|snap| {
            if snap.launcher != next {
                snap.launcher = next;
                true
            } else {
                false
            }
        });
    }

    /// Toggles the `../startmenu-concept` launcher at `route` (`"root"`, `"apps"`, etc.).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the launcher daemon and binary are both unavailable.
    pub fn toggle_launcher(&self, route: &str) -> Result<String, ServiceError> {
        let res = self.launcher.toggle(route);
        self.refresh_launcher();
        res
    }

    /// Opens the `omarchy-startmenu` Settings window.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the launcher cannot open Settings.
    pub fn open_launcher_settings(&self) -> Result<(), ServiceError> {
        self.launcher.open_settings()
    }

    /// Asks the running `omarchy-startmenu` daemon to refresh its menus and live theme.
    pub fn notify_launcher_refresh(&self) {
        let _ = self.launcher.refresh();
    }

    /// Shuts down the launcher daemon if this session owns an isolated dev socket.
    pub fn quit_isolated_launcher(&self) {
        self.launcher.quit_if_isolated();
    }

    /// Toggles Hokum Do Not Disturb and broadcasts the updated state immediately.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum is unavailable or rejects the toggle.
    pub fn toggle_dnd(&self) -> Result<bool, ServiceError> {
        let next_dnd = self.hokum.toggle_dnd()?;
        self.mutate_and_notify(|snap| {
            let next = HokumSnapshot {
                available: true,
                daemon_ready: true,
                dnd: next_dnd,
            };
            if snap.hokum != next {
                snap.hokum = next;
                true
            } else {
                false
            }
        });
        Ok(next_dnd)
    }

    /// Dismisses the newest Hokum notification card, or all cards when `all` is `true`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum cannot be reached.
    pub fn dismiss_notification(&self, all: bool) -> Result<(), ServiceError> {
        self.hokum.dismiss(all)
    }

    /// Invokes the newest Hokum notification card's default action.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum cannot be reached.
    pub fn invoke_notification(&self) -> Result<(), ServiceError> {
        self.hokum.invoke()
    }

    /// Opens Hokum's Control Center window on `section` (`Notifications`, `Sound`, `Bluetooth`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum is unavailable or fails to spawn.
    pub fn open_hokum(&self, section: HokumSection) -> Result<(), ServiceError> {
        self.hokum.open(section)
    }

    /// Sends a sample notification via `notify-send` for testing Hokum cards.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `notify-send` fails.
    pub fn send_test_notification(&self) -> Result<(), ServiceError> {
        self.hokum.send_test_notification()
    }

    fn mutate_and_notify(&self, update: impl FnOnce(&mut ShellSnapshot) -> bool) {
        let updated = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !update(&mut guard) {
                return;
            }
            guard.revision = guard.revision.saturating_add(1);
            guard.clone()
        };

        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for listener in listeners {
            listener(&updated);
        }
    }
}
