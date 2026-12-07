use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::OmarchyError;
use crate::model::{AppBadge, MenuItem, MenuKind};

/// Specification for a dynamic Omarchy shell provider.
#[derive(Clone, Copy, Debug)]
struct ShellProvider {
    script: &'static str,
    icon: &'static str,
    action_prefix: &'static str,
}

fn shell_provider(name: &str) -> Option<ShellProvider> {
    match name {
        "fonts" => Some(ShellProvider {
            script: "current=$(omarchy-font-current 2>/dev/null); omarchy-font-list 2>/dev/null | while read -r f; do [[ -z $f ]] && continue; printf '%s\\t%s\\t%s\\n' \"$f\" \"$f\" \"$current\"; done",
            icon: "",
            action_prefix: "omarchy-font-set",
        }),
        "power-profiles" => Some(ShellProvider {
            script: "current=$(powerprofilesctl get 2>/dev/null); omarchy-powerprofiles-list 2>/dev/null | while read -r p; do [[ -z $p ]] && continue; printf '%s\\t%s\\t%s\\n' \"$p\" \"$p\" \"$current\"; done",
            icon: "󰓅",
            action_prefix: "omarchy-powerprofiles-set autodetect",
        }),
        "kernels" => Some(ShellProvider {
            script: "current=$(omarchy-kernel get 2>/dev/null); omarchy-kernel list 2>/dev/null | while read -r k; do [[ -z $k ]] && continue; printf '%s\\t%s\\t%s\\n' \"$k\" \"$k\" \"$current\"; done",
            icon: "",
            action_prefix: "omarchy-kernel set",
        }),
        "languages" => Some(ShellProvider {
            script: "current=$(omarchy-language 2>/dev/null); omarchy-language list 2>/dev/null | while IFS=$'\\t' read -r name code english; do [[ -z $code ]] && continue; printf '%s\\t%s\\t%s\\t%s\\n' \"$name\" \"$code\" \"$current\" \"$english\"; done",
            icon: "",
            action_prefix: "omarchy-language",
        }),
        _ => None,
    }
}

/// Runs a named Omarchy shell provider (`fonts`, `power-profiles`, `kernels`, `languages`).
///
/// # Errors
/// Returns [`OmarchyError::SpawnCommand`] if `bash` cannot be launched.
pub fn load_shell_provider(
    menu_id: &str,
    provider_key: &str,
) -> Result<Vec<MenuItem>, OmarchyError> {
    let Some(spec) = shell_provider(provider_key) else {
        return Ok(Vec::new());
    };
    let output = Command::new("bash")
        .args(["-lc", spec.script])
        .stdin(Stdio::null())
        .output()
        .map_err(|source| OmarchyError::SpawnCommand {
            command: format!("provider:{provider_key}"),
            source,
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_provider_rows(&stdout, menu_id, spec))
}

fn parse_provider_rows(stdout: &str, menu_id: &str, spec: ShellProvider) -> Vec<MenuItem> {
    let mut rows = Vec::new();
    let mut taken_ids = HashSet::new();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        let raw_label = parts.first().copied().unwrap_or_default();
        let value = parts
            .get(1)
            .copied()
            .filter(|s| !s.is_empty())
            .unwrap_or(raw_label);
        let current = parts.get(2).copied().unwrap_or_default();
        let english = parts.get(3).copied().unwrap_or_default();

        if raw_label.is_empty() {
            continue;
        }
        let mut row_id = format!("{menu_id}.{}", slugify(value));
        while !taken_ids.insert(row_id.clone()) {
            row_id.push('-');
        }
        let icon = if value == current {
            "✓".to_owned()
        } else {
            spec.icon.to_owned()
        };
        let search_terms = if english.is_empty() {
            Vec::new()
        } else {
            vec![english.to_owned()]
        };
        rows.push(MenuItem {
            id: row_id,
            parent: menu_id.to_owned(),
            kind: MenuKind::Action,
            icon,
            label: raw_label.to_owned(),
            action: format!("{} {}", spec.action_prefix, shell_quote(value)),
            provider_menu: Some(menu_id.to_owned()),
            search_terms,
            ..MenuItem::default()
        });
    }
    rows
}

/// Scans standard XDG application directories for launchable `.desktop` entries.
#[must_use]
pub fn load_desktop_apps() -> Vec<MenuItem> {
    let dirs = xdg_application_dirs();
    load_desktop_apps_from(&dirs)
}

/// Scans `.desktop` entries from explicit directories (higher priority directories first).
#[must_use]
pub fn load_desktop_apps_from(dirs: &[PathBuf]) -> Vec<MenuItem> {
    let mut seen = HashSet::new();
    let mut apps = Vec::new();

    for dir in dirs {
        let Ok(read_dir) = fs::read_dir(dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Some(file_stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !seen.insert(file_stem.to_owned()) {
                continue;
            }
            if let Some(item) = parse_desktop_file(file_stem, &path) {
                apps.push(item);
            }
        }
    }

    apps.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    apps
}

fn parse_desktop_file(app_id: &str, path: &Path) -> Option<MenuItem> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name = None;
    let mut generic_name = None;
    let mut comment = None;
    let mut icon = None;
    let mut exec = None;
    let mut entry_type = None;
    let mut keywords: Vec<String> = Vec::new();
    let mut hidden = false;
    let mut no_display = false;
    let mut terminal = false;
    let mut startup_wm_class = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Type" => entry_type = Some(value.to_owned()),
            "Name" => name = Some(value.to_owned()),
            "GenericName" => generic_name = Some(value.to_owned()),
            "Comment" => comment = Some(value.to_owned()),
            "Icon" => icon = Some(value.to_owned()),
            "Exec" => exec = Some(value.to_owned()),
            "StartupWMClass" => startup_wm_class = Some(value.to_owned()),
            "Keywords" => {
                keywords = value
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display = value.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if hidden || no_display {
        return None;
    }
    if entry_type.as_deref() != Some("Application") {
        return None;
    }
    let label = name.filter(|s| !s.is_empty())?;
    let raw_exec = exec.filter(|s| !s.is_empty())?;
    let cleaned_exec = strip_desktop_field_codes(&raw_exec);
    let badge = classify_app_badge(&cleaned_exec, terminal, startup_wm_class.as_deref());
    let action = if terminal {
        format!("omarchy-launch-tui {}", shell_quote(&cleaned_exec))
    } else {
        format!("uwsm-app -- {cleaned_exec}")
    };

    let description = generic_name.or(comment).unwrap_or_default();
    let mut aliases = Vec::new();
    if !description.is_empty() {
        aliases.push(description.clone());
    }
    aliases.extend(keywords);

    Some(MenuItem {
        id: format!("apps.{app_id}"),
        parent: "apps".to_owned(),
        kind: MenuKind::App,
        badge,
        icon: "󰣆".to_owned(),
        app_icon: icon.unwrap_or_default(),
        app_id: app_id.to_owned(),
        label,
        description,
        action,
        aliases,
        ..MenuItem::default()
    })
}

fn classify_app_badge(exec: &str, terminal: bool, wm_class: Option<&str>) -> AppBadge {
    let lower_exec = exec.to_ascii_lowercase();
    if lower_exec.contains("omarchy-launch-webapp")
        || lower_exec.contains("omarchy-launch-or-focus-webapp")
        || wm_class.is_some_and(|wm| wm.starts_with("chrome-") || wm.starts_with("brave-"))
    {
        return AppBadge::WebApp;
    }
    if terminal
        || lower_exec.contains("omarchy-launch-tui")
        || lower_exec.contains("tui.tile")
        || lower_exec.contains("xdg-terminal-exec")
        || lower_exec.contains("-tui")
    {
        return AppBadge::Tui;
    }
    AppBadge::None
}

fn strip_desktop_field_codes(exec: &str) -> String {
    let mut out = String::with_capacity(exec.len());
    let mut chars = exec.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '%'
            && let Some(&next) = chars.peek()
        {
            chars.next();
            if next == '%' {
                out.push('%');
            }
            continue;
        }
        out.push(ch);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn xdg_application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    for dir in data_dirs.split(':').filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(dir).join("applications"));
    }
    dirs
}

/// Converts a value into an ASCII lowercase hyphenated slug matching Omarchy's `MenuModel.slugify`.
#[must_use]
pub fn slugify(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_dash = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "item".to_owned()
    } else {
        out
    }
}

/// Single-quotes a string safely for POSIX / bash shell arguments.
#[must_use]
pub fn shell_quote(value: &str) -> String {
    let escaped = value.replace('\'', "'\\''");
    format!("'{escaped}'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_entry_and_skips_nodisplay() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=Firefox\nGenericName=Web Browser\nExec=firefox %u\nIcon=firefox\nKeywords=web;internet;\n",
        )
        .expect("write firefox");
        fs::write(
            dir.path().join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=true\nNoDisplay=true\n",
        )
        .expect("write hidden");

        let apps = load_desktop_apps_from(&[dir.path().to_path_buf()]);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "apps.firefox");
        assert_eq!(apps[0].label, "Firefox");
        assert_eq!(apps[0].description, "Web Browser");
        assert_eq!(apps[0].action, "uwsm-app -- firefox");
        assert_eq!(apps[0].badge, AppBadge::None);
        assert!(apps[0].aliases.contains(&"internet".to_owned()));
    }

    #[test]
    fn classifies_tui_and_web_app_badges() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("grafana.desktop"),
            "[Desktop Entry]\nType=Application\nName=Grafana\nExec=omarchy-launch-webapp https://grafana.internal\n",
        )
        .expect("write grafana");
        fs::write(
            dir.path().join("btop.desktop"),
            "[Desktop Entry]\nType=Application\nName=btop\nExec=btop\nTerminal=true\n",
        )
        .expect("write btop");
        fs::write(
            dir.path().join("docker.desktop"),
            "[Desktop Entry]\nType=Application\nName=Docker\nExec=xdg-terminal-exec --app-id=TUI.tile -e omarchy-launch-docker-tui\n",
        )
        .expect("write docker");

        let apps = load_desktop_apps_from(&[dir.path().to_path_buf()]);
        let by_id: std::collections::HashMap<_, _> =
            apps.iter().map(|a| (a.id.as_str(), a.badge)).collect();
        assert_eq!(by_id.get("apps.grafana"), Some(&AppBadge::WebApp));
        assert_eq!(by_id.get("apps.btop"), Some(&AppBadge::Tui));
        assert_eq!(by_id.get("apps.docker"), Some(&AppBadge::Tui));
    }
}
