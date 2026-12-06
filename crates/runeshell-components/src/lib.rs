//! Demonstration desktop shell components built with `runeshell-core`, `rune`, and `strata-kit`.

pub mod quick_panel;
pub mod status_bar;

#[cfg(test)]
mod tests;

pub use quick_panel::{QUICK_PANEL_ID, QuickPanel};
pub use status_bar::{BAR_HEIGHT, STATUS_BAR_ID, StatusBar};
