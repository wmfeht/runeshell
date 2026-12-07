//! Open Wayland/Hyprland window discovery for unified Start Menu search.

use std::process::{Command, Stdio};

use serde::Deserialize;

/// An open window discovered from Hyprland's IPC (`hyprctl clients -j`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWindow {
    pub address: String,
    pub title: String,
    pub class: String,
    pub workspace: String,
}

#[derive(Deserialize)]
struct HyprClient {
    #[serde(default)]
    address: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    class: String,
    #[serde(default)]
    mapped: bool,
    #[serde(default)]
    workspace: HyprWorkspace,
}

#[derive(Default, Deserialize)]
struct HyprWorkspace {
    #[serde(default)]
    name: String,
}

/// Queries Hyprland for currently mapped windows. Returns an empty list outside Hyprland.
#[must_use]
pub fn load_open_windows() -> Vec<OpenWindow> {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return Vec::new();
    }
    let Ok(output) = Command::new("hyprctl")
        .args(["clients", "-j"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_hypr_clients_json(&String::from_utf8_lossy(&output.stdout))
}

/// Parses `hyprctl clients -j` JSON into mapped [`OpenWindow`] entries.
#[must_use]
pub fn parse_hypr_clients_json(raw: &str) -> Vec<OpenWindow> {
    let Ok(clients) = serde_json::from_str::<Vec<HyprClient>>(raw) else {
        return Vec::new();
    };
    clients
        .into_iter()
        .filter(|c| {
            c.mapped && !c.address.is_empty() && (!c.title.is_empty() || !c.class.is_empty())
        })
        .map(|c| {
            let title = if c.title.is_empty() {
                c.class.clone()
            } else {
                c.title
            };
            OpenWindow {
                address: c.address,
                title,
                class: c.class,
                workspace: c.workspace.name,
            }
        })
        .collect()
}

/// Shell action string to focus a Hyprland window by address.
#[must_use]
pub fn focus_window_action(address: &str) -> String {
    format!("hyprctl dispatch focuswindow address:{address}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hyprctl_clients_json() {
        let raw = r#"[
            {"address":"0x123","title":"Neovim - startmenu","class":"com.mitchellh.ghostty","mapped":true,"workspace":{"name":"2"}},
            {"address":"0x456","title":"Hidden","class":"hidden","mapped":false,"workspace":{"name":"1"}}
        ]"#;
        let wins = parse_hypr_clients_json(raw);
        assert_eq!(wins.len(), 1);
        assert_eq!(wins[0].address, "0x123");
        assert_eq!(wins[0].workspace, "2");
        assert_eq!(
            focus_window_action(&wins[0].address),
            "hyprctl dispatch focuswindow address:0x123"
        );
    }
}
