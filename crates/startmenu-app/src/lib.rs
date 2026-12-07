//! Rune GUI, Strata-styled start menu view, in-process overlay embedding (`WI-07`), and Unified
//! Interactive Shell Settings window (`WI-08`).

pub mod embed;
pub mod preview;
pub mod settings;
pub mod state;
pub mod view;

/// Default Wayland `app_id` used for standalone preview/settings windows.
pub const APP_ID: &str = "org.omarchy.Startmenu";

pub use embed::{
    EmbeddedLauncherConfig, LAUNCHER_OVERLAY_NAMESPACE, LauncherOverlayHandle, mount_overlay,
};
pub use preview::run_preview;
pub use settings::run_settings;
pub use startmenu_omarchy::{
    BuiltInMenuRoute, ResolvedMenuRoute, parse_omarchy_menu_route, resolve_omarchy_menu_route,
};
