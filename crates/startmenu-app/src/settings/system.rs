//! System & Integrations page: `idle.screensaver`/`idle.lock` controls, monitor workspace block
//! assignments, IPC socket & compatibility mode, and Hokum status (`WI-08`).

use rune::{El, col, row, text};
use startmenu_style::Look;

use super::SettingsState;
use super::controls::{
    BadgeTone, Range, RowSpec, badge_pill, group_card, keyed_number_stepper, option_row,
    section_heading, switch_row,
};

/// Searchable keywords for global settings search across the System & Integrations page.
pub const SEARCH_KEYWORDS: &str = "system integrations idle screensaver lock timeout power stayawake monitor workspace blocks ipc socket runeshell.sock compat startmenu hokum notifications dbus";

/// Returns `true` if `needle` (already lowercased) matches any setting on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state
        .diagnostics
        .ipc_socket
        .to_ascii_lowercase()
        .contains(needle)
        || state
            .diagnostics
            .hokum_status
            .to_ascii_lowercase()
            .contains(needle)
        || state
            .diagnostics
            .monitor_workspace_blocks
            .iter()
            .any(|(b, m)| {
                b.to_ascii_lowercase().contains(needle) || m.to_ascii_lowercase().contains(needle)
            })
}

/// Builds all visible System & Integrations page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = idle_section(state, look, &matches) {
        out.push(section_heading(look, "IDLE & POWER (shell.json)", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = monitors_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "MONITOR WORKSPACE BLOCKS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = ipc_hokum_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "IPC & HOKUM INTEGRATIONS", first));
        out.push(card);
    }

    out
}

fn idle_section(state: &SettingsState, look: &Look, matches: &impl Fn(&str) -> bool) -> Option<El> {
    let mut rows = Vec::new();

    if matches("idle screensaver timeout seconds power stayawake") {
        let ctrl = keyed_number_stepper(
            look,
            "idle-screensaver".to_owned(),
            "Screensaver timeout".to_owned(),
            state.shell_config.idle.screensaver as f64,
            Range::new(0.0, 3600.0, 15.0),
            "s",
            false,
            |s, v, _| {
                let lock = s.shell_config.idle.lock;
                s.set_idle_timeouts(v.round().max(0.0) as u64, lock);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "idle-screensaver",
                "Screensaver timeout",
                "Seconds of inactivity before triggering screensaver (0 disables).",
            ),
            ctrl,
        )));
    }

    if matches("idle lock screen timeout seconds security") {
        let ctrl = keyed_number_stepper(
            look,
            "idle-lock".to_owned(),
            "Screen lock timeout".to_owned(),
            state.shell_config.idle.lock as f64,
            Range::new(0.0, 7200.0, 30.0),
            "s",
            false,
            |s, v, _| {
                let screensaver = s.shell_config.idle.screensaver;
                s.set_idle_timeouts(screensaver, v.round().max(0.0) as u64);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "idle-lock",
                "Lock timeout",
                "Seconds of inactivity before locking the Wayland session.",
            ),
            ctrl,
        )));
    }

    group_card(look, rows)
}

fn monitors_section(
    state: &SettingsState,
    look: &Look,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let static_match = matches("monitor monitors workspace blocks connectors displays");
    let dynamic_match = !needle.is_empty()
        && state
            .diagnostics
            .monitor_workspace_blocks
            .iter()
            .any(|(b, m)| {
                b.to_ascii_lowercase().contains(needle) || m.to_ascii_lowercase().contains(needle)
            });
    if !static_match && !dynamic_match {
        return None;
    }
    let kit = &look.kit;
    let c = &kit.c;
    let mut rows: Vec<Option<El>> = Vec::new();

    if state.diagnostics.monitor_workspace_blocks.is_empty() {
        rows.push(Some(
            row()
                .w_full()
                .px(18.0)
                .py(14.0)
                .child(
                    text("No monitor workspace blocks found in ~/.local/state/omarchy/monitors/workspaces.")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        ));
    } else {
        for (idx, (block, connector)) in state
            .diagnostics
            .monitor_workspace_blocks
            .iter()
            .enumerate()
        {
            if !static_match
                && !block.to_ascii_lowercase().contains(needle)
                && !connector.to_ascii_lowercase().contains(needle)
            {
                continue;
            }
            rows.push(Some(option_row(
                look,
                RowSpec::new(
                    &format!("monitor-block-{idx}"),
                    connector,
                    "Assigned workspace slot block from Omarchy monitor state.",
                ),
                badge_pill(look, format!("Block {block}"), BadgeTone::Accent),
            )));
        }
    }

    group_card(look, rows)
}

fn ipc_hokum_section(
    state: &SettingsState,
    look: &Look,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let kit = &look.kit;
    let c = &kit.c;
    let mut rows = Vec::new();

    if matches("ipc socket runeshell.sock unix path")
        || (!needle.is_empty()
            && state
                .diagnostics
                .ipc_socket
                .to_ascii_lowercase()
                .contains(needle))
    {
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "ipc-socket-path",
                "Active IPC socket",
                "Unified runeshell IPC endpoint handling bar, launcher, and settings commands.",
            ),
            col().child(
                text(state.diagnostics.ipc_socket.clone())
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .truncate_middle(),
            ),
        )));
    }

    if matches("compat startmenu socket legacy ipc omarchy-startmenu") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "compat-startmenu-socket",
                "Legacy Start Menu socket compat",
                "Expose compatibility bridge for tools calling legacy omarchy-startmenu IPC.",
            ),
            state.diagnostics.compat_startmenu_socket,
            |s, on, _| {
                s.set_compat_startmenu_socket(on);
            },
        )));
    }

    if matches("hokum notifications audio bluetooth control center status dbus")
        || (!needle.is_empty()
            && state
                .diagnostics
                .hokum_status
                .to_ascii_lowercase()
                .contains(needle))
    {
        let tone = if state
            .diagnostics
            .hokum_status
            .to_ascii_lowercase()
            .contains("ready")
            || state
                .diagnostics
                .hokum_status
                .to_ascii_lowercase()
                .contains("connected")
        {
            BadgeTone::Accent
        } else {
            BadgeTone::Muted
        };
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "hokum-status",
                "Hokum notifications & OSD",
                "Desktop notification daemon and audio/Bluetooth control center integration.",
            ),
            badge_pill(look, state.diagnostics.hokum_status.clone(), tone),
        )));
    }

    group_card(look, rows)
}
