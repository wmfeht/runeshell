//! Core shell runtime, declarative surface specifications, and multi-overlay Wayland host
//! built on top of `rune` (`wgpu` + `zwlr_layer_shell_v1`) and `strata-kit`.

mod exclusive_zone;
pub mod host;
pub mod preview;
pub mod surface;

#[cfg(test)]
mod tests;

pub use host::ShellHost;
pub use surface::{
    ShellAction, ShellComponent, ShellDispatcher, ShellPrefs, SurfaceContext, SurfaceHost,
    SurfacePlacement, SurfaceSpec, SurfaceSummary,
};

/// Wayland `app_id` registered for the shell daemon and preview host.
pub const APP_ID: &str = "org.runeshell.Shell";
