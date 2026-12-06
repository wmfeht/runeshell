//! Strata icon rendering helpers and Start Menu Lucide icon extensions.
//!
//! File-type and interface icons resolve directly through `strata-kit`'s bundled Lucide and
//! Catppuccin icon catalogs, applying Strata's optical stroke-weight scaling (`stroke_scale`).

use rune::{Color, El, Icon, icon};
pub use strata_kit::icons::{
    IconName, IconSet, IconStrokeContext, catppuccin, is_catppuccin, lucide, stroke_scale,
};

use crate::entry_icon;

macro_rules! lucide_icon {
    ($name:literal, $body:literal) => {
        Icon {
            name: $name,
            view: 24.0,
            body: concat!(
                r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">"#,
                $body,
                "</g>"
            ),
        }
    };
}

/// Lucide `moon` icon (Suspend / Sleep).
pub static MOON: Icon = lucide_icon!(
    "startmenu-moon",
    r#"<path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/>"#
);

/// Lucide `log-out` icon (Session logout).
pub static LOG_OUT: Icon = lucide_icon!(
    "startmenu-log-out",
    r#"<path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><polyline points="16 17 21 12 16 7"/><line x1="21" x2="9" y1="12" y2="12"/>"#
);

/// Lucide `power` icon (Shutdown).
pub static POWER: Icon = lucide_icon!(
    "startmenu-power",
    r#"<path d="M12 2v10"/><path d="M18.4 6.6a9 9 0 1 1-12.77.04"/>"#
);

/// Lucide `server` icon (Kubernetes / infrastructure tools).
pub static SERVER: Icon = lucide_icon!(
    "startmenu-server",
    r#"<rect width="20" height="8" x="2" y="2" rx="2" ry="2"/><rect width="20" height="8" x="2" y="14" rx="2" ry="2"/><line x1="6" x2="6.01" y1="6" y2="6"/><line x1="6" x2="6.01" y1="18" y2="18"/>"#
);

/// Lucide `activity` icon (System monitor / btop).
pub static ACTIVITY: Icon = lucide_icon!(
    "startmenu-activity",
    r#"<path d="M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2"/>"#
);

/// Lucide `chart-line` icon (Metrics / Grafana).
pub static CHART_LINE: Icon = lucide_icon!(
    "startmenu-chart-line",
    r#"<path d="M3 3v16a2 2 0 0 0 2 2h16"/><path d="m19 9-5 5-4-4-3 3"/>"#
);

/// Lucide `bell` icon (Alerts / PagerDuty).
pub static BELL: Icon = lucide_icon!(
    "startmenu-bell",
    r#"<path d="M10.268 21a2 2 0 0 0 3.464 0"/><path d="M3.262 15.326A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326"/>"#
);

/// Lucide `calendar` icon.
pub static CALENDAR: Icon = lucide_icon!(
    "startmenu-calendar",
    r#"<path d="M8 2v4"/><path d="M16 2v4"/><rect width="18" height="18" x="3" y="4" rx="2"/><path d="M3 10h18"/>"#
);

/// Lucide `calculator` icon.
pub static CALCULATOR: Icon = lucide_icon!(
    "startmenu-calculator",
    r#"<rect width="16" height="20" x="4" y="2" rx="2"/><line x1="8" x2="16" y1="6" y2="6"/><line x1="16" x2="16" y1="14" y2="18"/><path d="M16 10h.01"/><path d="M12 10h.01"/><path d="M8 10h.01"/><path d="M12 14h.01"/><path d="M8 14h.01"/><path d="M12 18h.01"/><path d="M8 18h.01"/>"#
);

/// Lucide `message-square` icon (Comms / Chat).
pub static MESSAGE_SQUARE: Icon = lucide_icon!(
    "startmenu-message-square",
    r#"<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>"#
);

/// Lucide `pin-off` icon (Unpin shortcut).
pub static PIN_OFF: Icon = lucide_icon!(
    "startmenu-pin-off",
    r#"<path d="M12 17v5"/><path d="M15 9.34V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H7.89"/><path d="m2 2 20 20"/><path d="M9 9v1.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h11"/>"#
);

/// Renders any Rune [`Icon`] using Strata's optical stroke-weight scaling for interface chrome.
#[must_use]
pub fn render_icon(art: &'static Icon, points: f32, color: Color) -> El {
    icon(art, points)
        .icon_stroke_scale(stroke_scale(art, points, IconStrokeContext::Interface))
        .color(color)
        .a11y_hidden()
}

/// Renders a file or folder icon using Strata's exact `entry_icon` + `strata-kit` catalog pipeline.
///
/// When `icons` is a Catppuccin brand-color set (`catppuccin::MOCHA` / `catppuccin::LATTE`),
/// language/config icons (`strata-ctp-*`) draw in their brand colors while generic Lucide file
/// icons (`strata-file-text`, `strata-image`, `strata-folder`, etc.) tint with `default_color`.
/// When `icons` is `lucide::SET`, all icons tint uniformly with `default_color`.
#[must_use]
pub fn render_file_icon(
    icons: IconSet,
    filename: &str,
    is_dir: bool,
    points: f32,
    default_color: Color,
) -> El {
    let key = entry_icon::icon_for_entry(filename, is_dir);
    let fallback = if is_dir {
        IconName::Folder
    } else {
        IconName::File
    };
    let art = (icons.named)(key).unwrap_or_else(|| (icons.icon)(fallback));
    render_icon(art, points, default_color)
}

/// Visual icon specification for an application or Omarchy menu row.
#[derive(Clone, Copy, Debug)]
pub struct AppIconSpec {
    pub art: &'static Icon,
    /// When true (e.g. Strata's own brand mark), renders on an inverted accent badge tile.
    pub branded_tile: bool,
}

/// Resolves an Omarchy menu item or desktop app to a Strata-consistent Lucide/Strata vector icon.
#[must_use]
pub fn resolve_app_icon(
    icons: IconSet,
    item_id: &str,
    app_id: &str,
    label: &str,
    is_container: bool,
    is_tui: bool,
    is_web_app: bool,
) -> AppIconSpec {
    let haystack = format!("{item_id} {app_id} {label}").to_ascii_lowercase();

    // Strata's own brand mark.
    if haystack.contains("strata") {
        return AppIconSpec {
            art: (icons.icon)(IconName::StrataLogo),
            branded_tile: true,
        };
    }

    // Specific apps, Omarchy categories & developer/infra tools matching Strata's Lucide style.
    let art = if contains_any(
        &haystack,
        &[
            "terminal",
            "ghostty",
            "alacritty",
            "kitty",
            "foot",
            "wezterm",
            "tmux",
            "shell",
            "bash",
        ],
    ) {
        (icons.icon)(IconName::Terminal)
    } else if contains_any(&haystack, &["keybinding", "keyboard", "hotkey"]) {
        (icons.icon)(IconName::Keyboard)
    } else if contains_any(&haystack, &["about", "info", "manual"]) {
        (icons.icon)(IconName::Info)
    } else if contains_any(&haystack, &["learn"]) && is_container {
        (icons.icon)(IconName::Help)
    } else if contains_any(&haystack, &["trigger", "toggle"]) && is_container {
        (icons.icon)(IconName::Sliders)
    } else if contains_any(&haystack, &["install"]) {
        (icons.icon)(IconName::PackagePlus)
    } else if contains_any(&haystack, &["remove", "uninstall", "trash"]) {
        (icons.icon)(IconName::Trash)
    } else if contains_any(&haystack, &["share", "send"]) {
        (icons.icon)(IconName::Send)
    } else if contains_any(&haystack, &["font"]) {
        (icons.icon)(IconName::FileType)
    } else if contains_any(&haystack, &["clock", "time", "date"]) {
        (icons.icon)(IconName::Recent)
    } else if contains_any(&haystack, &["wifi", "wi-fi", "network", "vpn", "dns"]) {
        (icons.icon)(IconName::Network)
    } else if contains_any(&haystack, &["printer", "print"]) {
        (icons.icon)(IconName::Printer)
    } else if contains_any(
        &haystack,
        &["display", "monitor", "screen", "top-bar", "bar"],
    ) {
        (icons.icon)(IconName::Monitor)
    } else if contains_any(&haystack, &["audio", "volume", "sound", "mic"]) {
        (icons.icon)(IconName::Volume)
    } else if contains_any(&haystack, &["k9s", "kubernetes", "kubectl", "server"]) {
        &SERVER
    } else if contains_any(&haystack, &["docker", "lazydocker", "podman", "container"]) {
        (icons.named)("strata-box").unwrap_or_else(|| (icons.icon)(IconName::Blocks))
    } else if contains_any(&haystack, &["btop", "htop", "activity"]) {
        &ACTIVITY
    } else if contains_any(
        &haystack,
        &["grafana", "prometheus", "metrics", "analytics"],
    ) {
        &CHART_LINE
    } else if contains_any(&haystack, &["pagerduty", "alert", "notify", "notification"]) {
        &BELL
    } else if contains_any(
        &haystack,
        &[
            "firefox", "chromium", "chrome", "brave", "browser", "zen", "vivaldi", "helium",
        ],
    ) {
        (icons.icon)(IconName::Globe)
    } else if contains_any(
        &haystack,
        &[
            "neovim", "nvim", "vim", "vscode", "code", "zed", "cursor", "opencode", "helix",
            "emacs", "ide",
        ],
    ) {
        (icons.icon)(IconName::Code)
    } else if contains_any(
        &haystack,
        &["1password", "bitwarden", "keepass", "password"],
    ) {
        (icons.named)("strata-key-round").unwrap_or_else(|| (icons.icon)(IconName::Key))
    } else if contains_any(
        &haystack,
        &["obsidian", "notes", "markdown", "notion", "docs"],
    ) {
        (icons.icon)(IconName::FileText)
    } else if contains_any(&haystack, &["calendar", "schedule"]) {
        &CALENDAR
    } else if contains_any(&haystack, &["calculator", "calc", "qalculate"]) {
        &CALCULATOR
    } else if contains_any(
        &haystack,
        &[
            "discord",
            "community",
            "slack",
            "signal",
            "whatsapp",
            "telegram",
            "messages",
            "comms",
            "mail",
            "hey",
            "thunderbird",
            "zoom",
        ],
    ) {
        &MESSAGE_SQUARE
    } else if contains_any(&haystack, &["spotify", "music", "cider", "cliamp"]) {
        (icons.icon)(IconName::Music)
    } else if contains_any(
        &haystack,
        &["youtube", "mpv", "vlc", "video", "obs", "media"],
    ) {
        (icons.icon)(IconName::Videos)
    } else if contains_any(
        &haystack,
        &[
            "photos",
            "imv",
            "pinta",
            "gimp",
            "image",
            "screenshot",
            "capture",
            "background",
            "wallpaper",
        ],
    ) {
        (icons.icon)(IconName::Pictures)
    } else if contains_any(&haystack, &["lock"]) {
        (icons.icon)(IconName::Lock)
    } else if contains_any(&haystack, &["suspend", "sleep", "hibernate"]) {
        &MOON
    } else if contains_any(&haystack, &["logout", "log out"]) {
        &LOG_OUT
    } else if contains_any(&haystack, &["reboot", "restart", "update"]) {
        (icons.icon)(IconName::Refresh)
    } else if contains_any(&haystack, &["shutdown", "power", "system"]) {
        &POWER
    } else if contains_any(&haystack, &["appearance", "theme", "style"]) {
        (icons.icon)(IconName::Palette)
    } else if contains_any(&haystack, &["setup", "config", "settings"]) {
        (icons.icon)(IconName::Settings)
    } else if contains_any(&haystack, &["git", "lazygit", "github"]) {
        (icons.icon)(IconName::GitBranch)
    } else if is_container || contains_any(&haystack, &["files", "nautilus", "dolphin", "thunar"]) {
        (icons.icon)(IconName::Folder)
    } else if is_web_app {
        (icons.icon)(IconName::Globe)
    } else if is_tui {
        (icons.icon)(IconName::Terminal)
    } else {
        (icons.icon)(IconName::AppWindow)
    };

    AppIconSpec {
        art,
        branded_tile: false,
    }
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_strata_and_core_app_icons() {
        let set = catppuccin::for_background(true);
        let strata = resolve_app_icon(
            set,
            "apps.io.github.lgse.Strata",
            "io.github.lgse.Strata",
            "Strata",
            false,
            false,
            false,
        );
        assert!(strata.branded_tile);
        assert_eq!(strata.art.name, "strata-logo");

        let term = resolve_app_icon(
            set,
            "apps.ghostty",
            "com.mitchellh.ghostty",
            "Terminal",
            false,
            false,
            false,
        );
        assert!(!term.branded_tile);
        assert_eq!(term.art.name, "strata-terminal");

        let btop = resolve_app_icon(set, "apps.btop", "btop", "btop", false, true, false);
        assert_eq!(btop.art.name, "startmenu-activity");

        let webapp = resolve_app_icon(
            set,
            "apps.custom",
            "custom",
            "Custom Portal",
            false,
            false,
            true,
        );
        assert_eq!(webapp.art.name, "strata-globe");
    }
}
