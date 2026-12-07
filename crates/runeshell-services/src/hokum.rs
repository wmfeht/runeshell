//! Client and reactive Do Not Disturb watcher for Anomalyco's Hokum
//! (`org.freedesktop.Notifications` daemon + Sound & Bluetooth control center).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use startmenu_style::SurfaceEffects;

use crate::ServiceError;
use crate::theme::ShellTheme;

#[cfg(test)]
mod tests;

const BIN_ENV: &str = "RUNESHELL_HOKUM_BIN";
const CONFIG_HOME_ENV: &str = "RUNESHELL_HOKUM_CONFIG_HOME";
const WATCH_RETRY_DELAY: Duration = Duration::from_millis(800);

/// Control center section opened via `hokum`, `hokum sound`, or `hokum bt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HokumSection {
    Notifications,
    Sound,
    Bluetooth,
}

impl HokumSection {
    /// Parses an IPC section string (`notifications`, `sound`, `bt`, `bluetooth`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "notifications" | "settings" => Some(Self::Notifications),
            "sound" | "audio" | "volume" => Some(Self::Sound),
            "bt" | "bluetooth" => Some(Self::Bluetooth),
            _ => None,
        }
    }

    const fn cli_arg(self) -> Option<&'static str> {
        match self {
            Self::Notifications => None,
            Self::Sound => Some("sound"),
            Self::Bluetooth => Some("bt"),
        }
    }
}

/// Observable Hokum daemon and Do Not Disturb state exposed to shell components.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HokumSnapshot {
    /// Whether the `hokum` binary is available on this host/environment.
    pub available: bool,
    /// Whether `hokum service` is responding on the session D-Bus (`app.hokum.Daemon`).
    pub daemon_ready: bool,
    /// Current Do Not Disturb state reported by Hokum.
    pub dnd: bool,
}

impl HokumSnapshot {
    /// Snapshot used when Hokum is not installed or cached.
    #[must_use]
    pub const fn unavailable() -> Self {
        Self {
            available: false,
            daemon_ready: false,
            dnd: false,
        }
    }
}

#[derive(Deserialize)]
struct DndPayload {
    dnd: bool,
}

/// Parses a single JSON line emitted by `hokum dnd --json [--watch]`.
#[must_use]
pub fn parse_dnd_json_line(line: &str) -> Option<bool> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<DndPayload>(trimmed)
        .ok()
        .map(|payload| payload.dnd)
}

/// Process & D-Bus CLI client driving Anomalyco's Hokum.
#[derive(Clone, Debug)]
pub struct HokumClient {
    binary_path: Option<PathBuf>,
    config_home: Option<PathBuf>,
}

impl HokumClient {
    /// Discovers the `hokum` binary from `RUNESHELL_HOKUM_BIN`, `.cache/hokum/hokum`, a sibling
    /// `../hokum` build, or `PATH`, plus the isolated `RUNESHELL_HOKUM_CONFIG_HOME` directory when
    /// running inside `scripts/hyprland-dev.sh`.
    #[must_use]
    pub fn discover() -> Self {
        let config_home = std::env::var_os(CONFIG_HOME_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            binary_path: discover_binary(),
            config_home,
        }
    }

    /// Creates a client pointing at an explicit binary path (for deterministic tests).
    #[must_use]
    pub fn from_path(binary_path: Option<PathBuf>) -> Self {
        Self {
            binary_path,
            config_home: None,
        }
    }

    /// Creates a client with explicit binary and isolated config-home paths (for tests).
    #[must_use]
    pub fn from_paths(binary_path: Option<PathBuf>, config_home: Option<PathBuf>) -> Self {
        Self {
            binary_path,
            config_home,
        }
    }

    /// Returns `true` when a `hokum` binary was discovered.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.binary_path.is_some()
    }

    /// Captures an initial [`HokumSnapshot`] (probing `hokum dnd --json` only when a session bus
    /// is configured).
    #[must_use]
    pub fn snapshot(&self) -> HokumSnapshot {
        let Some(_) = &self.binary_path else {
            return HokumSnapshot::unavailable();
        };
        if !has_session_bus() {
            return HokumSnapshot {
                available: true,
                daemon_ready: false,
                dnd: false,
            };
        }
        match self.query_dnd() {
            Some(dnd) => HokumSnapshot {
                available: true,
                daemon_ready: true,
                dnd,
            },
            None => HokumSnapshot {
                available: true,
                daemon_ready: false,
                dnd: false,
            },
        }
    }

    /// Queries the current Do Not Disturb flag via `hokum dnd --json`.
    #[must_use]
    pub fn query_dnd(&self) -> Option<bool> {
        let bin = self.binary_path.as_ref()?;
        let out = Command::new(bin)
            .args(["dnd", "--json"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8(out.stdout).ok()?;
        parse_dnd_json_line(&text)
    }

    /// Toggles Do Not Disturb via `hokum dnd toggle --json` and returns the new state.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum is unavailable or fails to toggle DND.
    pub fn toggle_dnd(&self) -> Result<bool, ServiceError> {
        let bin = self
            .binary_path
            .as_ref()
            .ok_or(ServiceError::HokumUnavailable)?;
        let out = Command::new(bin)
            .args(["dnd", "toggle", "--json"])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(ServiceError::HokumReply(if err.is_empty() {
                "hokum dnd toggle failed".to_owned()
            } else {
                err
            }));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        parse_dnd_json_line(&text).ok_or_else(|| ServiceError::HokumReply(text.trim().to_owned()))
    }

    /// Dismisses the newest notification card, or all cards when `all` is `true`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum is unavailable or spawning fails.
    pub fn dismiss(&self, all: bool) -> Result<(), ServiceError> {
        let bin = self
            .binary_path
            .as_ref()
            .ok_or(ServiceError::HokumUnavailable)?;
        let mut cmd = Command::new(bin);
        cmd.arg("dismiss");
        if all {
            cmd.arg("--all");
        }
        let _ = cmd.stdin(Stdio::null()).output()?;
        Ok(())
    }

    /// Invokes the newest notification card's default action via `hokum invoke`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum is unavailable or spawning fails.
    pub fn invoke(&self) -> Result<(), ServiceError> {
        let bin = self
            .binary_path
            .as_ref()
            .ok_or(ServiceError::HokumUnavailable)?;
        let _ = Command::new(bin)
            .arg("invoke")
            .stdin(Stdio::null())
            .output()?;
        Ok(())
    }

    /// Opens Hokum's Control Center window on `section` (`Notifications`, `Sound`, or `Bluetooth`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if Hokum is unavailable or spawning fails.
    pub fn open(&self, section: HokumSection) -> Result<(), ServiceError> {
        let bin = self
            .binary_path
            .as_ref()
            .ok_or(ServiceError::HokumUnavailable)?;
        let mut cmd = Command::new(bin);
        if let Some(arg) = section.cli_arg() {
            cmd.arg(arg);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }

    /// Sends a demonstration desktop notification via `notify-send` so Hokum cards can be tested
    /// directly from RuneShell.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `notify-send` is missing or fails.
    pub fn send_test_notification(&self) -> Result<(), ServiceError> {
        let status = Command::new("notify-send")
            .args([
                "-a",
                "RuneShell",
                "-i",
                "dialog-information",
                "Hokum Notifications Active",
                "Spring notification cards, Sound, and Bluetooth are wired into RuneShell.",
            ])
            .stdin(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(ServiceError::HokumReply(
                "notify-send exited with non-zero status".to_owned(),
            ))
        }
    }

    /// Writes an updated `themes/runeshell.kdl` inside `RUNESHELL_HOKUM_CONFIG_HOME/hokum/` so
    /// Hokum cards match the active `runeshell` / `strata-kit` theme live.
    ///
    /// No-ops when `RUNESHELL_HOKUM_CONFIG_HOME` is unset so host user configs are never mutated.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] if writing the theme file fails.
    pub fn sync_theme(&self, theme: &ShellTheme) -> Result<(), ServiceError> {
        let Some(config_home) = &self.config_home else {
            return Ok(());
        };
        write_theme_kdl(config_home, theme)
    }

    /// Spawns a background watcher streaming `hokum dnd --json --watch` so Do Not Disturb changes
    /// propagate reactively into all shell surfaces without polling.
    pub fn spawn_dnd_watcher(
        &self,
        running: Arc<AtomicBool>,
        on_update: impl Fn(HokumSnapshot) + Send + 'static,
    ) {
        let Some(bin) = self.binary_path.clone() else {
            return;
        };
        if !has_session_bus() {
            return;
        }

        let _ = thread::Builder::new()
            .name("runeshell-hokum-watch".to_owned())
            .spawn(move || {
                while running.load(Ordering::Acquire) {
                    let spawned = Command::new(&bin)
                        .args(["dnd", "--json", "--watch"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn();

                    match spawned {
                        Ok(mut child) => {
                            if let Some(stdout) = child.stdout.take() {
                                let mut reader = BufReader::new(stdout);
                                let mut line = String::new();
                                while running.load(Ordering::Acquire) {
                                    line.clear();
                                    match reader.read_line(&mut line) {
                                        Ok(0) => break,
                                        Ok(_) => {
                                            if let Some(dnd) = parse_dnd_json_line(&line) {
                                                on_update(HokumSnapshot {
                                                    available: true,
                                                    daemon_ready: true,
                                                    dnd,
                                                });
                                            }
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }
                            let _ = child.kill();
                            let _ = child.wait();
                            if running.load(Ordering::Acquire) {
                                on_update(HokumSnapshot {
                                    available: true,
                                    daemon_ready: false,
                                    dnd: false,
                                });
                                thread::sleep(WATCH_RETRY_DELAY);
                            }
                        }
                        Err(_) => {
                            thread::sleep(WATCH_RETRY_DELAY);
                        }
                    }
                }
            });
    }
}

/// Maps RuneShell's [`SurfaceEffects`] drop-shadow and glow configuration onto one of Hokum's
/// four validated `shadow` token presets (`"flat"`, `"soft"`, `"deep"`, `"glow"`).
#[must_use]
pub fn hokum_shadow_token(effects: &SurfaceEffects) -> &'static str {
    if effects.glow_on {
        "glow"
    } else if effects.shadow_on {
        if effects.shadow_blur >= 24.0
            || effects.shadow_offset_y.abs() >= 10.0
            || effects.shadow_spread >= 4.0
        {
            "deep"
        } else {
            "soft"
        }
    } else {
        "flat"
    }
}

/// Renders a Hokum KDL v2 theme matching `theme`'s `strata-kit` palette, corner roundness,
/// typography, hairlines, transparency, drop-shadow, and glow tokens.
#[must_use]
pub fn render_theme_kdl(theme: &ShellTheme) -> String {
    let look = &theme.look;
    let c = &look.kit.c;

    let radius = look.round(10.0).round().clamp(0.0, 20.0) as u32;
    let badge_radius = look.round(6.0).round().clamp(0.0, 12.0) as u32;
    let shadow = hokum_shadow_token(&theme.effects);

    let fill_alpha = if look.transparency.enabled {
        look.transparency.overlay_color(c.bg_base).a
    } else {
        0.98
    };
    let fill = rgba_hex(c.bg_base.r, c.bg_base.g, c.bg_base.b, fill_alpha);
    let layer_pill = rgb_hex(c.layer_01.r, c.layer_01.g, c.layer_01.b);
    let text = rgb_hex(c.text_strong.r, c.text_strong.g, c.text_strong.b);
    let muted = rgb_hex(c.text_muted.r, c.text_muted.g, c.text_muted.b);
    let faint = rgb_hex(c.text_faint.r, c.text_faint.g, c.text_faint.b);
    let (border_line, critical_border_line) = if theme.effects.panel_border {
        let border_width = theme
            .effects
            .panel_border_width
            .filter(|w| w.is_finite() && *w > 0.0)
            .map(|w| w.round().clamp(1.0, 8.0) as u32)
            .unwrap_or(1);
        let border_src = theme.effects.panel_border_color.unwrap_or(c.border_base);
        let border_card = rgba_hex(border_src.r, border_src.g, border_src.b, border_src.a);
        let danger_hex = rgb_hex(c.danger.fg.r, c.danger.fg.g, c.danger.fg.b);
        (
            format!("border {border_width} \"{border_card}\""),
            format!("border 2 \"{danger_hex}\""),
        )
    } else {
        (
            "border 0 \"#00000000\"".to_owned(),
            "border 0 \"#00000000\"".to_owned(),
        )
    };
    let border_muted = rgba_hex(
        c.border_muted.r,
        c.border_muted.g,
        c.border_muted.b,
        c.border_muted.a,
    );
    let accent = rgb_hex(c.bg_accent.r, c.bg_accent.g, c.bg_accent.b);
    let danger = rgb_hex(c.danger.fg.r, c.danger.fg.g, c.danger.fg.b);

    format!(
        r#"// Auto-synced by runeshell from active theme `{id}` ({name}).
name "RuneShell"

tokens {{
    width 340
    radius {radius}
    badge-radius {badge_radius}
    padding 12 14
    gap 8
    spacing 8
    icon-size 18
    font "mono"
    font-size 12
    title-weight 600
    fill "{fill}"
    text "{text}"
    muted "{muted}"
    faint "{faint}"
    {border_line}
    accent "{accent}"
    shadow "{shadow}"
    mark "icon"
    enter "slide"
    motion 0.28 0.08
}}

template "card" {{
    row gap=8 align="center" {{
        badge size=18 radius={badge_radius}
        text "{{source|upper}}" size=10 weight=600 tracking=0.8 color="accent" lines=1 grow=#true
        row padding-x=6 padding-y=2 radius={badge_radius} fill="{layer_pill}" border="{border_muted}" {{
            text "{{time}}" size=10 color="muted"
        }}
        close size=20 radius={badge_radius} color="faint"
    }}
    row height=1 fill="{border_muted}"
    row gap=10 {{
        col gap=3 grow=#true {{
            if "summary" {{ text "{{summary}}" size=13 weight="title" color="text" }}
            if "body" {{ text "{{body}}" size=12 color="muted" lines=6 }}
            if "value" {{ progress height=5 radius=3 color="accent" }}
        }}
        if "image" {{ image width=44 height=44 radius={badge_radius} }}
    }}
    actions gap=6
}}

rule urgency="critical" {{
    tokens {{
        {critical_border_line}
        accent "{danger}"
    }}
}}
"#,
        id = theme.id,
        name = theme.name,
    )
}

fn write_theme_kdl(config_home: &Path, theme: &ShellTheme) -> Result<(), ServiceError> {
    let target = config_home
        .join("hokum")
        .join("themes")
        .join("runeshell.kdl");
    let kdl = render_theme_kdl(theme);
    crate::config::write_file_atomic(&target, kdl.as_bytes())
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    let c = v.clamp(0.0, 1.0);
    let srgb = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn f32_to_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rgb_hex(r: f32, g: f32, b: f32) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        linear_to_srgb_u8(r),
        linear_to_srgb_u8(g),
        linear_to_srgb_u8(b)
    )
}

fn rgba_hex(r: f32, g: f32, b: f32, a: f32) -> String {
    let alpha = f32_to_u8(a);
    if alpha == 0xff {
        rgb_hex(r, g, b)
    } else {
        format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            linear_to_srgb_u8(r),
            linear_to_srgb_u8(g),
            linear_to_srgb_u8(b),
            alpha
        )
    }
}

fn has_session_bus() -> bool {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS")
        .is_some_and(|v| !v.is_empty() && !v.to_string_lossy().contains("/nonexistent/"))
}

fn discover_binary() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os(BIN_ENV).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for rel in [
            ".cache/hokum/hokum",
            "../hokum/target/release/hokum",
            "../hokum/target/debug/hokum",
        ] {
            let candidate = cwd.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join("hokum"))
        .find(|p| p.is_file())
}
