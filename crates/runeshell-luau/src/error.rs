use std::path::PathBuf;

use thiserror::Error;

/// Errors produced by the `runeshell-luau` extension runtime.
#[derive(Debug, Error)]
pub enum LuauError {
    /// Failed to read a file on disk.
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Failed to parse a `manifest.toml` file.
    #[error("invalid manifest at {path}: {message}")]
    ManifestParse { path: PathBuf, message: String },

    /// Manifest failed semantic validation (e.g., invalid ID, duplicate setting key, unsafe entry path).
    #[error("invalid manifest for extension '{extension_id}': {message}")]
    ManifestValidation {
        extension_id: String,
        message: String,
    },

    /// Extension attempted to invoke a host API without declaring the required capability.
    #[error("extension '{extension_id}' is missing required capability '{capability}' for {api}")]
    CapabilityDenied {
        extension_id: String,
        capability: String,
        api: String,
    },

    /// Failed to lower a Luau table/value into a declarative `ViewNode`.
    #[error("invalid ViewNode at {path}: {message}")]
    ViewNodeLowering { path: String, message: String },

    /// Luau VM execution exceeded its configured per-turn interrupt budget.
    #[error("extension '{extension_id}' exceeded interrupt budget ({budget_ms}ms)")]
    InterruptTimeout {
        extension_id: String,
        budget_ms: u64,
    },

    /// Runtime error inside a Luau script or callback.
    #[error("Luau runtime error in extension '{extension_id}': {message}")]
    Runtime {
        extension_id: String,
        message: String,
        traceback: String,
    },

    /// Extension ID was not found in the manager.
    #[error("extension '{0}' not found")]
    ExtensionNotFound(String),

    /// IPC target was not registered by any loaded extension.
    #[error("IPC target '{0}' is not registered")]
    IpcTargetNotFound(String),

    /// Host bridge returned an error.
    #[error("host error: {0}")]
    Host(#[from] HostError),

    /// File watcher setup or runtime error.
    #[error("extension watcher error: {0}")]
    Watcher(String),
}

/// Errors returned by [`crate::HostBridge`] implementations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HostError {
    /// Capability or operation is not implemented by the active host bridge.
    #[error("unsupported host operation: {0}")]
    Unsupported(String),

    /// Invalid argument passed from Luau into the host bridge.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Resource, socket handle, or file not found.
    #[error("not found: {0}")]
    NotFound(String),

    /// Operation failed in the underlying host service.
    #[error("{0}")]
    OperationFailed(String),
}

/// Convenience result alias for [`crate::HostBridge`] methods.
pub type HostResult<T> = Result<T, HostError>;
