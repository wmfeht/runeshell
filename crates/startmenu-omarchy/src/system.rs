//! User session identity and footer power/session actions.

use std::fs;

use crate::model::MenuTree;

/// Session identity displayed in the Start Menu footer (`username`, `hostname · Omarchy`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub username: String,
    pub hostname: String,
    pub distro: String,
    pub initial: String,
}

impl SessionInfo {
    /// Discovers current user, hostname, and Omarchy branding from the environment.
    #[must_use]
    pub fn discover() -> Self {
        let username = std::env::var("USER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("LOGNAME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "user".to_owned());
        let hostname = fs::read_to_string("/etc/hostname")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("HOSTNAME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "omarchy".to_owned());
        let initial = username
            .chars()
            .next()
            .map_or_else(|| "U".to_owned(), |c| c.to_uppercase().to_string());

        Self {
            username,
            hostname,
            distro: "Omarchy".to_owned(),
            initial,
        }
    }

    /// Secondary footer subtitle (`hostname · Omarchy`).
    #[must_use]
    pub fn subtitle(&self) -> String {
        format!("{} · {}", self.hostname, self.distro)
    }
}

/// Kind of footer power/session control.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PowerActionKind {
    Lock,
    Suspend,
    Logout,
    Reboot,
    Shutdown,
}

/// Action descriptor for one of the 5 footer session buttons.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerAction {
    pub kind: PowerActionKind,
    pub label: &'static str,
    pub command: String,
    pub danger: bool,
}

/// Resolves the 5 footer session actions from the loaded Omarchy [`MenuTree`], falling back to
/// Omarchy's standard system commands when the menu entry is absent.
#[must_use]
pub fn footer_power_actions(tree: &MenuTree) -> [PowerAction; 5] {
    let cmd = |id: &str, fallback: &str| {
        tree.get(id)
            .map(|item| item.action.trim())
            .filter(|action| !action.is_empty())
            .unwrap_or(fallback)
            .to_owned()
    };

    [
        PowerAction {
            kind: PowerActionKind::Lock,
            label: "Lock",
            command: cmd("system.lock", "omarchy-system-lock"),
            danger: false,
        },
        PowerAction {
            kind: PowerActionKind::Suspend,
            label: "Suspend",
            command: cmd("system.suspend", "systemctl suspend"),
            danger: false,
        },
        PowerAction {
            kind: PowerActionKind::Logout,
            label: "Log out",
            command: cmd("system.logout", "omarchy-system logout"),
            danger: false,
        },
        PowerAction {
            kind: PowerActionKind::Reboot,
            label: "Reboot",
            command: cmd("system.reboot", "omarchy-system reboot"),
            danger: false,
        },
        PowerAction {
            kind: PowerActionKind::Shutdown,
            label: "Power off",
            command: cmd("system.shutdown", "omarchy-system shutdown"),
            danger: true,
        },
    ]
}
