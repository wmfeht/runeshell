//! Desktop shell chrome, 5-zone bar composer, shared panel UI primitives, and built-in shell
//! components built with `runeshell-core`, `rune`, and `strata-kit`.

pub mod bar_chrome;
pub mod panel_ui;
pub mod quick_panel;
pub mod status_bar;

#[cfg(test)]
mod tests;

pub use bar_chrome::{
    BarBackgroundMode, BarChromePalette, BarGlyph, BarIconButtonSpec, BarMetrics, BarSlotKind,
    FiveZoneBarOptions, FiveZoneGeometry, FiveZoneSizes, FiveZoneSlots, NERD_FONT_FAMILY,
    OMARCHY_ICON_FONT_FAMILY, ZoneSpan, bar_icon_button, bar_icon_button_el, compose_five_zone_bar,
    compute_five_zone_geometry, optical_glyph,
};
pub use panel_ui::{
    ActionTone, MenuRowSpec, PanelSliderSpec, SegmentOption, menu_row, normalize_slider_position,
    panel_action_button, panel_card_frame, panel_hero, panel_section_header, panel_separator,
    panel_slider, segmented_control, toggle_switch,
};
pub use quick_panel::{QUICK_PANEL_ID, QuickPanel};
pub use status_bar::{BAR_HEIGHT, STATUS_BAR_ID, StatusBar};
