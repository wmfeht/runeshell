use std::path::PathBuf;
use thiserror::Error;

/// Errors returned while loading or persisting Omarchy start menu state.
#[derive(Debug, Error)]
pub enum OmarchyError {
    #[error("failed to read {path}: {source}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to write {path}: {source}")]
    WriteFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid menu JSONC: {0}")]
    InvalidMenuJsonc(#[from] serde_json::Error),
    #[error("invalid pins TOML in {path}: {source}")]
    InvalidPinsToml {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("failed to serialize pins TOML: {0}")]
    SerializePinsToml(#[from] toml::ser::Error),
    #[error("command `{command}` failed: {source}")]
    SpawnCommand {
        command: String,
        #[source]
        source: std::io::Error,
    },
}
