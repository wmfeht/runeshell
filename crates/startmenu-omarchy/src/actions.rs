use std::process::{Command, Stdio};

use crate::error::OmarchyError;

/// Spawns an Omarchy menu shell action detached from the start menu process,
/// optionally passing a Wayland `XDG_ACTIVATION_TOKEN` so launched windows focus cleanly.
///
/// # Errors
/// Returns [`OmarchyError::SpawnCommand`] if `bash` cannot be spawned.
pub fn spawn_action(action: &str, activation_token: Option<&str>) -> Result<(), OmarchyError> {
    let trimmed = action.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut cmd = Command::new("bash");
    cmd.args(["-lc", trimmed])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(token) = activation_token.filter(|t| !t.is_empty()) {
        cmd.env("XDG_ACTIVATION_TOKEN", token);
    }
    cmd.spawn().map_err(|source| OmarchyError::SpawnCommand {
        command: trimmed.to_owned(),
        source,
    })?;
    Ok(())
}
