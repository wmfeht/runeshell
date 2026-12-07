//! Appearance page modeled directly on Strata's `settings_dialog/appearance_page.rs`
//! and `settings_dialog/transparency_section.rs`.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Align, Color, Cursor, El, ScrollSpec, Tx, col, el, row, text};
use startmenu_style::{
    BundledTheme, CornerRoundness, DEFAULT_GLOW_BLUR, DEFAULT_GLOW_OFFSET_X, DEFAULT_GLOW_OFFSET_Y,
    DEFAULT_GLOW_SPREAD, DEFAULT_SHADOW_BLUR, DEFAULT_SHADOW_OFFSET_X, DEFAULT_SHADOW_OFFSET_Y,
    DEFAULT_SHADOW_SPREAD, FileIconColors, IconName, LauncherLayout, Look, OmarchyVariant,
    PaletteColors, PinnedLayout, ScrollbarHoverWidth, ThemeMode, bounded_scroll_with_bar,
    bundled_themes, normalized_effect_blur, normalized_effect_offset, normalized_effect_spread,
    normalized_menu_backdrop_dim, normalized_surface_transparency, normalized_unfocused_multiplier,
};

use super::bridge::{BASE_FONT_SIZE_STOPS, BorderSurface};
use super::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, Range, RowSpec, action_button, badge_pill, body_font,
    card_surface, choice_menu, group_card, keyed_number_stepper, number_field_el, option_row,
    panel_border, row_title_font, search_field, section_heading, section_heading_font,
    segmented_toggles, segmented_toggles_owned, settings_bar_look, slider_field_el, switch_row,
};
use super::{SettingsState, ThemeFilter};

const UNFOCUSED_SNAPS: &[f64] = &[1.0];
const ZERO_SNAP: &[f64] = &[0.0];

/// Searchable keywords for global settings search across the Appearance page.
pub const SEARCH_KEYWORDS: &str = "appearance theme omarchy quattro variant hokum kdl library palette colors dark light bundled strata text font typeface family typography base size scale layout omacast pinned tiles list shape corner roundness hyprland rounding panel border menu border popups tooltip launcher menu notifications scrollbar scrollbars expand width transparency translucent opacity frosted glass blur unfocused file icons catppuccin lucide effects element glow bar glow spread offset drop shadow bar shadow backdrop dim darken scrim animations reduce motion preset presets atmosphere reset theme defaults";

/// Returns `true` if `needle` (already lowercased) matches any setting on the Appearance page.
#[must_use]
pub fn matches_search(needle: &str) -> bool {
    needle.is_empty() || SEARCH_KEYWORDS.contains(needle)
}

/// Builds all visible Appearance page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    // ── THEME ─────────────────────────────────────────────────────────────────
    let theme_card = theme_source_section(state, look, &matches, menu_layer);
    let theme_lib = matches("theme library palette colors dark light bundled strata")
        .then(|| theme_library_section(state, look));

    if theme_card.is_some() || theme_lib.is_some() {
        out.push(section_heading(look, "THEME", first));
        first = false;
        if let Some(card) = theme_card {
            out.push(card);
        }
        if let Some(lib) = theme_lib {
            out.push(lib);
        }
    }

    // ── TEXT ──────────────────────────────────────────────────────────────────
    let text_card = text_section(state, look, &matches, menu_layer);
    if let Some(card) = text_card {
        out.push(section_heading(look, "TEXT", first));
        first = false;
        out.push(card);
    }

    // ── LAYOUT ────────────────────────────────────────────────────────────────
    let layout_card = layout_section(state, look, &matches);
    if let Some(card) = layout_card {
        out.push(section_heading(look, "LAYOUT", first));
        first = false;
        out.push(card);
    }

    // ── SHAPE (ROUNDED CORNERS & BORDER) ──────────────────────────────────────
    let shape_card = shape_section(state, look, &matches);
    if let Some(card) = shape_card {
        out.push(section_heading(look, "SHAPE", first));
        first = false;
        out.push(card);
    }

    // ── SCROLLBARS ────────────────────────────────────────────────────────────
    let scrollbars_card = scrollbars_section(state, look, &matches);
    if let Some(card) = scrollbars_card {
        out.push(section_heading(look, "SCROLLBARS", first));
        first = false;
        out.push(card);
    }

    // ── TRANSPARENCY ──────────────────────────────────────────────────────────
    let transparency_card = transparency_section(state, look, &matches);
    if let Some(card) = transparency_card {
        out.push(section_heading(look, "TRANSPARENCY", first));
        first = false;
        out.push(card);
    }

    // ── FILE ICONS ────────────────────────────────────────────────────────────
    if matches("file icons brand catppuccin theme lucide colors") {
        out.push(section_heading(look, "FILE ICONS", first));
        first = false;
        if let Some(card) = file_icons_section(state, look, menu_layer) {
            out.push(card);
        }
    }

    // ── EFFECTS & MOTION ──────────────────────────────────────────────────────
    let effects_card = effects_section(state, look, &matches);
    if let Some(card) = effects_card {
        out.push(section_heading(look, "EFFECTS & MOTION", first));
        out.push(card);
    }

    out
}

fn theme_source_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let omarchy_avail = state.omarchy_available();
    let follows_omarchy = omarchy_avail && state.settings.mode == ThemeMode::Omarchy;
    let mut rows = Vec::new();

    if omarchy_avail && matches("follow omarchy quattro system theme live switch") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "omarchy",
                "Follow Omarchy",
                "Use the active Omarchy Quattro theme and switch when the system theme changes.",
            ),
            follows_omarchy,
            |s, on, _| {
                s.update_settings(|cfg| {
                    cfg.mode = if on {
                        ThemeMode::Omarchy
                    } else {
                        ThemeMode::Theme
                    };
                });
            },
        )));
    }

    if omarchy_avail && matches("omarchy variant lighter darker contrast surface") {
        let slug = state.active_omarchy_slug().map(str::to_owned);
        let current = state.settings.omarchy_variant(slug.as_deref());
        let choices = [
            ("Lighter", OmarchyVariant::Lighter),
            ("Darker", OmarchyVariant::Darker),
            ("Contrast", OmarchyVariant::Contrast),
        ];
        let current_label = choices
            .iter()
            .find_map(|&(label, variant)| (variant == current).then_some(label))
            .unwrap_or("Darker");
        let menu = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("omarchy-variant"),
                title: Cow::Borrowed("Omarchy variant"),
                current: current_label.to_owned(),
                disabled: !follows_omarchy,
                options: choices
                    .into_iter()
                    .map(|(label, variant)| {
                        ChoiceOption::new(label, current == variant, move |s, _| {
                            let Some(active_slug) = s.active_omarchy_slug().map(str::to_owned)
                            else {
                                return;
                            };
                            s.update_settings(|cfg| {
                                cfg.set_omarchy_variant(&active_slug, variant);
                            });
                        })
                    })
                    .collect(),
            },
            menu_layer,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "omarchy-variant",
                "Omarchy variant",
                "Lighter or darker launcher surfaces, or stronger contrast. Keeps following your system theme.",
            )
            .indented()
            .disabled(!follows_omarchy),
            menu,
        )));
    }

    if matches("current theme active palette swatch") {
        let desc = if follows_omarchy {
            "Managed by Omarchy. Turn off Follow Omarchy to pick a theme manually."
        } else {
            "Choose a theme from the library below."
        };
        let preview = row()
            .gap(look.space.md)
            .items_center()
            .child(palette_swatch(look, &look.palette))
            .child(
                text(look.theme_name.clone())
                    .font(body_font(look))
                    .color(look.kit.c.text_base),
            );
        rows.push(Some(option_row(
            look,
            RowSpec::new("current-theme", "Current theme", desc),
            preview,
        )));
    }

    if matches("hokum theme kdl sync notifications colors") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "hokum-theme-sync",
                "Sync Hokum theme (runeshell.kdl)",
                "Automatically regenerate Hokum's theme palette whenever the active shell theme changes.",
            ),
            state.diagnostics.hokum_theme_sync,
            |s, on, _| {
                s.set_hokum_theme_sync(on);
            },
        )));
    }

    group_card(look, rows)
}

fn theme_library_section(state: &SettingsState, look: &Look) -> El {
    let follows_omarchy = state.omarchy_available() && state.settings.mode == ThemeMode::Omarchy;
    let effective_id = state.look.theme_id.as_str();
    let query = state.theme_query.text.trim().to_ascii_lowercase();
    let filter = state.theme_filter;

    let toolbar = row()
        .w_full()
        .gap(look.space.md)
        .items_center()
        .child(
            text("THEME LIBRARY")
                .font(section_heading_font(look))
                .color(look.kit.c.text_muted)
                .grow(1.0),
        )
        .child(search_field(
            state,
            look,
            "settings-theme-search",
            "Search themes",
            |s| &s.theme_query,
            |s| &mut s.theme_query,
            Some(190.0),
        ))
        .child(segmented_toggles(
            look,
            "settings-theme-filter",
            vec![
                (
                    "All",
                    filter == ThemeFilter::All,
                    Rc::new(|s, _| s.theme_filter = ThemeFilter::All),
                ),
                (
                    "Light",
                    filter == ThemeFilter::Light,
                    Rc::new(|s, _| s.theme_filter = ThemeFilter::Light),
                ),
                (
                    "Dark",
                    filter == ThemeFilter::Dark,
                    Rc::new(|s, _| s.theme_filter = ThemeFilter::Dark),
                ),
            ],
        ));

    let divider = look
        .kit
        .alpha(look.kit.c.std_border, look.kit.c.std_border.a * 0.45);
    let matching: Vec<&BundledTheme> = bundled_themes()
        .iter()
        .filter(|theme| theme_matches(theme, filter, &query))
        .collect();

    let list_body = if matching.is_empty() {
        col()
            .key("settings-theme-catalog-empty")
            .w_full()
            .px(look.space.lg)
            .py(look.space.xl)
            .items_center()
            .child(
                text("No matching themes")
                    .font(look.kit.ty.ui)
                    .color(look.kit.c.text_muted)
                    .align(Align::Center),
            )
    } else {
        let mut inner = col().w_full().min_w(0.0).pb(look.space.xs);
        for (idx, theme) in matching.into_iter().enumerate() {
            let selected = !follows_omarchy && theme.id == effective_id;
            let card = theme_card(look, theme, selected, follows_omarchy);
            if idx == 0 {
                inner = inner.child(card);
            } else {
                inner = inner.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .border_sides([1.0, 0.0, 0.0, 0.0], divider)
                        .child(card),
                );
            }
        }
        inner
    };

    let radius = look.round(10.0);
    let viewport = col()
        .key("settings-theme-catalog-scroll")
        .w_full()
        .max_h(296.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.theme_bar.watch())
        .child(list_body);
    let scroller = bounded_scroll_with_bar::<SettingsState>(
        viewport,
        &state.theme_bar,
        "settings-theme-catalog-scrollbar",
        "settings-theme-catalog-scroll",
        settings_bar_look(look, 3.0, 6.0),
    )
    .radius(radius)
    .clip_soft(radius)
    .fill(card_surface(look))
    .border(1.0, panel_border(look));

    let mut section = col()
        .w_full()
        .pt(20.0)
        .gap(10.0)
        .child(toolbar)
        .child(scroller);
    if follows_omarchy {
        section = section.inert().layer_opacity(0.45);
    }
    section
}

fn theme_matches(theme: &BundledTheme, filter: ThemeFilter, query: &str) -> bool {
    let light = theme.is_light();
    let mode_ok = match filter {
        ThemeFilter::All => true,
        ThemeFilter::Light => light,
        ThemeFilter::Dark => !light,
    };
    let name_ok = query.is_empty() || theme.name.to_ascii_lowercase().contains(query);
    mode_ok && name_ok
}

fn theme_card(look: &Look, theme: &BundledTheme, selected: bool, disabled: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let id = theme.id.clone();
    let name = theme.name.clone();
    let kind_text = if theme.is_light() { "LIGHT" } else { "DARK" };
    let fill = if selected {
        kit.alpha(c.bg_accent, 0.10)
    } else {
        Color::TRANSPARENT
    };

    let mut right = row().gap(12.0).items_center().child(
        text(kind_text)
            .font(kit.ty.small)
            .color(c.text_muted)
            .a11y_hidden(),
    );
    if selected {
        right = right.child(look.icon_el(IconName::Check, 14.0, c.icon_accent));
    }

    let mut card = row()
        .key(format!("settings-theme-card-{}", theme.id))
        .role("button")
        .label(name.clone())
        .checked(selected)
        .w_full()
        .px(18.0)
        .py(13.0)
        .gap(16.0)
        .items_center()
        .fill(fill)
        .focus_ring(2.0, -2.0, c.border_focus)
        .focusable(!disabled)
        .disabled(disabled)
        .child(strata_swatch(look, theme, selected))
        .child(
            text(name)
                .font(row_title_font(look))
                .color(c.text_base)
                .grow(1.0)
                .a11y_hidden(),
        )
        .child(right);

    if !disabled {
        card = card
            .cursor(Cursor::Pointer)
            .hover(kit.alpha(c.bg_accent, 0.10))
            .press(c.pressed)
            .press_on_return()
            .on_press_tx(move |s: &mut SettingsState, _| {
                let chosen = id.clone();
                s.update_settings(|cfg| {
                    cfg.mode = ThemeMode::Theme;
                    cfg.theme = chosen;
                });
            });
    }
    card
}

fn palette_swatch(look: &Look, colors: &PaletteColors) -> El {
    let kit = &look.kit;
    let border = kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.6);
    let pill_r = look.round(999.0).min(5.0);
    let pills = [
        (colors.accent.color(), 14.0),
        (colors.danger.color(), 14.0),
        (colors.highlight.color(), 14.0),
        (colors.dim_text.color(), 6.0),
    ]
    .into_iter()
    .map(|(color, w)| el().size(w, 10.0).radius(pill_r).fill(color));

    row()
        .size(82.0, 30.0)
        .px(9.0)
        .gap(4.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(colors.background.color())
        .border(1.0, border)
        .a11y_hidden()
        .children(pills)
}

fn strata_swatch(look: &Look, theme: &BundledTheme, selected: bool) -> El {
    let kit = &look.kit;
    let (width, border) = if selected {
        (2.0, kit.c.border_focus)
    } else {
        (1.0, kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.6))
    };
    let pill_r = look.round(999.0).min(5.0);
    let colors = &theme.colors;
    let pills = [
        (colors.accent.color(), 14.0),
        (colors.danger.color(), 14.0),
        (colors.highlight.color(), 14.0),
        (colors.dim_text.color(), 6.0),
    ]
    .into_iter()
    .map(|(color, w)| el().size(w, 10.0).radius(pill_r).fill(color));

    row()
        .size(82.0, 30.0)
        .px(9.0)
        .gap(4.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(colors.background.color())
        .border(width, border)
        .a11y_hidden()
        .children(pills)
}

fn text_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();
    if matches("text interface font typeface family typography") {
        let picker = super::font_picker::build(state, look, menu_layer);
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "interface-font",
                "Interface font",
                "The typeface for bar, launcher menus, pinned items, and dialogs.",
            ),
            picker,
        )));
    }

    if matches("text base size font scale shell.toml bar display size") {
        let current_px = state.shell_style.font.base_size.round() as u32;
        let stops = BASE_FONT_SIZE_STOPS
            .iter()
            .map(|&px| {
                (
                    format!("{px}"),
                    current_px == px,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.set_base_font_size(px as f32);
                    }) as super::controls::PickHandler,
                )
            })
            .collect();
        let control = segmented_toggles_owned(look, "settings-base-font-size", stops);
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "base-font-size",
                "Shell base text size",
                "Discrete shell.toml [font] base-size stops (px) driving live bar and popup scaling.",
            ),
            control,
        )));
    }

    group_card(look, rows)
}

fn layout_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("layout launcher style dialog omacast centered wide wider start menu position") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "omacast-dialog",
                "Omacast dialog",
                "Swap the top-left Start Menu for a wider, centered Omacast-style command dialog.",
            ),
            state.settings.launcher_layout == LauncherLayout::Omacast,
            |s, on, _| {
                s.update_settings(|cfg| {
                    cfg.launcher_layout = if on {
                        LauncherLayout::Omacast
                    } else {
                        LauncherLayout::StartMenu
                    };
                });
            },
        )));
    }

    if matches("layout pinned items shortcuts tiles grid list view") {
        let current = state.settings.pinned_layout;
        let toggle = segmented_toggles(
            look,
            "settings-pinned-layout",
            vec![
                (
                    "Tiles",
                    current == PinnedLayout::Tiles,
                    Rc::new(|s: &mut SettingsState, _| {
                        s.update_settings(|cfg| cfg.pinned_layout = PinnedLayout::Tiles);
                    }),
                ),
                (
                    "List",
                    current == PinnedLayout::List,
                    Rc::new(|s: &mut SettingsState, _| {
                        s.update_settings(|cfg| cfg.pinned_layout = PinnedLayout::List);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "pinned-layout",
                "Pinned items",
                "Display pinned applications and shortcuts as large tiles or a compact list.",
            ),
            toggle,
        )));
    }

    group_card(look, rows)
}

fn shape_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("shape corner roundness rounded corners square radius percent") {
        let control = number_field_el(
            state,
            look,
            "settings-corner-roundness",
            "Corner roundness in percent",
            |s| &s.roundness_field,
            |s| &mut s.roundness_field,
            true,
            false,
            apply_corner_roundness,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "roundness",
                "Corner roundness",
                "Percent of the default corner radius, 0–200. 0 squares every corner.",
            ),
            control,
        )));
    }

    if matches("shape mirror hyprland decoration rounding radius sync") {
        let desc = format!(
            "Mirror Hyprland's decoration:rounding ({:.0}px) across shell popups and panels.",
            state.diagnostics.hyprland_rounding
        );
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "mirror-hyprland-rounding",
                "Mirror Hyprland rounding",
                &desc,
            ),
            state.diagnostics.mirror_hyprland_rounding,
            |s, on, _| {
                let anim = s.diagnostics.mirror_hyprland_animations;
                s.set_mirror_hyprland(on, anim);
            },
        )));
    }

    let presets_active = state.settings.theme_effect_presets;
    let ov = &state.settings.atmosphere_overrides;
    let border_disabled = !look.panel_border;
    if matches("shape panel border menu border popout frame outline preset atmosphere") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "panel-border",
                "Panel & menu border",
                "Show a border around the Start Menu and bar popout panels.",
            )
            .overridden(presets_active && ov.panel_border.is_some()),
            look.panel_border,
            |s, on, _| {
                s.update_atmosphere_setting(
                    |ov, preset| ov.set_panel_border(on, preset),
                    |cfg| cfg.panel_border = on,
                );
            },
        )));
    }

    if matches(
        "shape panel border menu border hyprland border active gradient frame outline width preset atmosphere",
    ) {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "hyprland-border",
                "Hyprland border",
                "Match Hyprland's active border color and width on the Start Menu and bar popout panels.",
            )
            .indented()
            .disabled(border_disabled)
            .overridden(presets_active && ov.hyprland_border.is_some()),
            look.hyprland_border_enabled,
            |s, on, _| {
                s.update_atmosphere_setting(
                    |ov, preset| ov.set_hyprland_border(on, preset),
                    |cfg| cfg.hyprland_border = on,
                );
            },
        )));
    }

    if matches("shape border width shell.toml hyprland popups tooltip launcher menu notifications")
    {
        for surface in BorderSurface::ALL {
            let current = surface.get(&state.shell_style).unwrap_or(1);
            let control = keyed_number_stepper(
                look,
                format!("border-width-{}", surface.key()),
                surface.label().to_owned(),
                f64::from(current),
                Range::new(0.0, 8.0, 1.0),
                "px",
                false,
                move |s, v, _| {
                    let px = v.round().clamp(0.0, 8.0) as u32;
                    s.set_surface_border_width(surface, Some(px));
                },
            );
            rows.push(Some(option_row(
                look,
                RowSpec::new(
                    surface.key(),
                    surface.label(),
                    "Per-surface shell.toml border width in logical pixels (0–8px).",
                )
                .indented(),
                control,
            )));
        }
    }

    group_card(look, rows)
}

fn scrollbars_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let sub_disabled = !state.settings.scrollbar_expand_on_hover;
    let mut rows = Vec::new();

    if matches("scrollbar scrollbars expand on hover widen grab") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "scrollbar-expand-on-hover",
                "Expand scrollbars on hover",
                "Widen scrollbars when hovering over them so they are easier to grab.",
            ),
            state.settings.scrollbar_expand_on_hover,
            |s, on, _| {
                s.update_settings(|cfg| cfg.scrollbar_expand_on_hover = on);
            },
        )));
    }

    if matches("scrollbar scrollbars expanded hover width thickness pixels") {
        let control = slider_field_el(
            state,
            look,
            "settings-scrollbar-hover-width",
            "Expanded scrollbar width",
            |s| &s.scrollbar_hover_width,
            |s| &mut s.scrollbar_hover_width,
            &[],
            sub_disabled,
            apply_scrollbar_hover_width,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "scrollbar-hover-width",
                "Expanded scrollbar width",
                "Width in pixels when hovering over a scrollbar.",
            )
            .indented()
            .disabled(sub_disabled),
            control,
        )));
    }

    group_card(look, rows)
}

fn effects_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let presets_active = state.settings.theme_effect_presets;
    let ov = &state.settings.atmosphere_overrides;
    let glow_disabled = !look.effects.glow_on;
    let shadow_disabled = !look.effects.shadow_on;
    let mut rows = Vec::new();

    if matches("effects preset presets atmosphere follow theme defaults reset") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "theme-effect-presets",
                "Follow theme atmosphere",
                "Apply curated glow, shadow, border, and backdrop presets for each theme.",
            ),
            presets_active,
            |s, on, _| {
                s.set_follow_theme_atmosphere(on);
            },
        )));

        if presets_active {
            let status_title = format!(
                "{} \u{00B7} {}",
                look.theme_name,
                look.active_preset.archetype.label()
            );
            let status_desc = if look.preset_is_curated {
                "Curated atmosphere preset active for this theme."
            } else {
                "Adaptive atmosphere fallback active for this theme."
            };
            let override_count = ov.override_count();
            let mut right = row()
                .key(format!(
                    "settings-atmosphere-status-controls-{override_count}"
                ))
                .gap(look.space.sm)
                .items_center();
            if override_count > 0 {
                right = right
                    .child(badge_pill(
                        look,
                        format!("{override_count} customized"),
                        BadgeTone::Accent,
                    ))
                    .child(action_button(
                        look,
                        "settings-reset-atmosphere-preset".to_owned(),
                        "Reset to preset",
                        Some(IconName::Refresh),
                        false,
                        false,
                        |s, _| {
                            s.reset_atmosphere_overrides();
                        },
                    ));
            } else {
                right = right.child(badge_pill(
                    look,
                    if look.preset_is_curated {
                        "Preset"
                    } else {
                        "Auto Fallback"
                    },
                    if look.preset_is_curated {
                        BadgeTone::Accent
                    } else {
                        BadgeTone::Muted
                    },
                ));
            }
            rows.push(Some(option_row(
                look,
                RowSpec::new("atmosphere-preset-status", &status_title, status_desc).indented(),
                right,
            )));
        }
    }

    if matches("effects element glow accent aura") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "glow",
                "Element glow",
                "Show accent glow around the launcher panel and dialogs.",
            )
            .overridden(presets_active && ov.element_glow.is_some()),
            look.effects.glow_on,
            |s, on, _| {
                s.update_atmosphere_setting(
                    |ov, preset| ov.set_element_glow(on, preset),
                    |cfg| cfg.element_glow = on,
                );
            },
        )));
    }
    if matches("effects element glow bar glow status bar apply to bar accent aura") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-glow",
                "Apply to bar",
                "Cast the configured accent glow from the status bar.",
            )
            .indented()
            .disabled(glow_disabled)
            .overridden(presets_active && ov.bar_glow.is_some()),
            look.effects.bar_glow,
            |s, on, _| {
                s.update_atmosphere_setting(
                    |ov, preset| ov.set_bar_glow(on, preset),
                    |cfg| cfg.bar_glow = on,
                );
            },
        )));
    }
    if matches("effects element glow blur radius softness") {
        let control = slider_field_el(
            state,
            look,
            "settings-glow-blur",
            "Glow blur",
            |s| &s.glow_blur,
            |s| &mut s.glow_blur,
            &[],
            glow_disabled,
            apply_glow_blur,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "glow-blur",
                "Glow blur",
                "Blur radius of the accent glow in logical pixels (0–48 px).",
            )
            .indented()
            .disabled(glow_disabled)
            .overridden(presets_active && ov.glow_blur.is_some()),
            control,
        )));
    }
    if matches("effects element glow spread size expand") {
        let control = slider_field_el(
            state,
            look,
            "settings-glow-spread",
            "Glow spread",
            |s| &s.glow_spread,
            |s| &mut s.glow_spread,
            ZERO_SNAP,
            glow_disabled,
            apply_glow_spread,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "glow-spread",
                "Glow spread",
                "Expand or contract the accent glow footprint (-12 to 24 px).",
            )
            .indented()
            .disabled(glow_disabled)
            .overridden(presets_active && ov.glow_spread.is_some()),
            control,
        )));
    }
    if matches("effects element glow offset horizontal x") {
        let control = slider_field_el(
            state,
            look,
            "settings-glow-offset-x",
            "Glow offset X",
            |s| &s.glow_offset_x,
            |s| &mut s.glow_offset_x,
            ZERO_SNAP,
            glow_disabled,
            apply_glow_offset_x,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "glow-offset-x",
                "Glow offset X",
                "Horizontal offset of the accent glow (-24 to 24 px).",
            )
            .indented()
            .disabled(glow_disabled)
            .overridden(presets_active && ov.glow_offset_x.is_some()),
            control,
        )));
    }
    if matches("effects element glow offset vertical y") {
        let control = slider_field_el(
            state,
            look,
            "settings-glow-offset-y",
            "Glow offset Y",
            |s| &s.glow_offset_y,
            |s| &mut s.glow_offset_y,
            ZERO_SNAP,
            glow_disabled,
            apply_glow_offset_y,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "glow-offset-y",
                "Glow offset Y",
                "Vertical offset of the accent glow (-24 to 24 px).",
            )
            .indented()
            .disabled(glow_disabled)
            .overridden(presets_active && ov.glow_offset_y.is_some()),
            control,
        )));
    }

    if matches("effects drop shadow elevation depth") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "drop-shadow",
                "Drop shadow",
                "Cast a soft drop shadow behind the launcher panel and floating shell surfaces.",
            )
            .overridden(presets_active && ov.element_shadow.is_some()),
            look.effects.shadow_on,
            |s, on, _| {
                s.update_atmosphere_setting(
                    |ov, preset| ov.set_element_shadow(on, preset),
                    |cfg| cfg.element_shadow = on,
                );
            },
        )));
    }
    if matches("effects drop shadow bar shadow status bar apply to bar elevation depth") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-shadow",
                "Apply to bar",
                "Cast the configured drop shadow from the status bar.",
            )
            .indented()
            .disabled(shadow_disabled)
            .overridden(presets_active && ov.bar_shadow.is_some()),
            look.effects.bar_shadow,
            |s, on, _| {
                s.update_atmosphere_setting(
                    |ov, preset| ov.set_bar_shadow(on, preset),
                    |cfg| cfg.bar_shadow = on,
                );
            },
        )));
    }
    if matches("effects drop shadow blur radius softness") {
        let control = slider_field_el(
            state,
            look,
            "settings-shadow-blur",
            "Shadow blur",
            |s| &s.shadow_blur,
            |s| &mut s.shadow_blur,
            &[],
            shadow_disabled,
            apply_shadow_blur,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "shadow-blur",
                "Shadow blur",
                "Blur radius of the drop shadow in logical pixels (0–48 px).",
            )
            .indented()
            .disabled(shadow_disabled)
            .overridden(presets_active && ov.shadow_blur.is_some()),
            control,
        )));
    }
    if matches("effects drop shadow spread size expand") {
        let control = slider_field_el(
            state,
            look,
            "settings-shadow-spread",
            "Shadow spread",
            |s| &s.shadow_spread,
            |s| &mut s.shadow_spread,
            ZERO_SNAP,
            shadow_disabled,
            apply_shadow_spread,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "shadow-spread",
                "Shadow spread",
                "Expand or contract the drop shadow footprint (-12 to 24 px).",
            )
            .indented()
            .disabled(shadow_disabled)
            .overridden(presets_active && ov.shadow_spread.is_some()),
            control,
        )));
    }
    if matches("effects drop shadow offset horizontal x") {
        let control = slider_field_el(
            state,
            look,
            "settings-shadow-offset-x",
            "Shadow offset X",
            |s| &s.shadow_offset_x,
            |s| &mut s.shadow_offset_x,
            ZERO_SNAP,
            shadow_disabled,
            apply_shadow_offset_x,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "shadow-offset-x",
                "Shadow offset X",
                "Horizontal offset of the drop shadow (-24 to 24 px).",
            )
            .indented()
            .disabled(shadow_disabled)
            .overridden(presets_active && ov.shadow_offset_x.is_some()),
            control,
        )));
    }
    if matches("effects drop shadow offset vertical y") {
        let control = slider_field_el(
            state,
            look,
            "settings-shadow-offset-y",
            "Shadow offset Y",
            |s| &s.shadow_offset_y,
            |s| &mut s.shadow_offset_y,
            ZERO_SNAP,
            shadow_disabled,
            apply_shadow_offset_y,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "shadow-offset-y",
                "Shadow offset Y",
                "Vertical offset of the drop shadow (-24 to 24 px).",
            )
            .indented()
            .disabled(shadow_disabled)
            .overridden(presets_active && ov.shadow_offset_y.is_some()),
            control,
        )));
    }

    if matches("effects menu backdrop dim dimming darken scrim background desktop opacity") {
        let control = slider_field_el(
            state,
            look,
            "settings-menu-backdrop-dim",
            "Menu backdrop dimming",
            |s| &s.menu_backdrop_dim,
            |s| &mut s.menu_backdrop_dim,
            &[],
            false,
            apply_menu_backdrop_dim,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "menu-backdrop-dim",
                "Menu backdrop dimming",
                "How much to darken the desktop behind the Start Menu (0% disables dimming).",
            )
            .overridden(presets_active && ov.menu_backdrop_dim.is_some()),
            control,
        )));
    }

    if matches("effects animations motion hyprland mirror reduce motion") {
        let hypr_state = if state.diagnostics.hyprland_animations_enabled {
            "enabled"
        } else {
            "disabled"
        };
        let desc = format!(
            "Follow Hyprland animations:enabled (currently {hypr_state}) to control shell transitions."
        );
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "mirror-hyprland-animations",
                "Mirror Hyprland animations",
                &desc,
            ),
            state.diagnostics.mirror_hyprland_animations,
            |s, on, _| {
                let rounding = s.diagnostics.mirror_hyprland_rounding;
                s.set_mirror_hyprland(rounding, on);
            },
        )));
    }
    group_card(look, rows)
}

fn transparency_section(
    state: &SettingsState,
    look: &Look,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let t = state.settings.transparency;
    let sub_disabled = !t.enabled;
    let mut rows = Vec::new();

    if matches("transparency effects translucent opacity clear alpha") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "transparency",
                "Transparency effects",
                "Make launcher and window surfaces translucent while keeping text and icons opaque.",
            ),
            t.enabled,
            |s, on, _| {
                s.update_settings(|cfg| cfg.transparency.enabled = on);
            },
        )));
    }

    if matches("background transparency opacity panel alpha") {
        let control = slider_field_el(
            state,
            look,
            "settings-background-transparency",
            "Background transparency",
            |s| &s.bg_transparency,
            |s| &mut s.bg_transparency,
            &[],
            sub_disabled,
            apply_background_transparency,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "background-transparency",
                "Background transparency",
                "Transparency of the main launcher and settings background (0% is solid).",
            )
            .indented()
            .disabled(sub_disabled),
            control,
        )));
    }

    if matches("raised surface transparency chrome cards search tiles") {
        let control = slider_field_el(
            state,
            look,
            "settings-raised-transparency",
            "Raised surface transparency",
            |s| &s.raised_transparency,
            |s| &mut s.raised_transparency,
            &[],
            sub_disabled,
            apply_raised_transparency,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "raised-transparency",
                "Raised surface transparency",
                "Independent transparency for raised chrome such as search fields, cards, and tiles.",
            )
            .indented()
            .disabled(sub_disabled),
            control,
        )));
    }

    if matches("frosted glass backdrop blur sheen transparency") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "frosted-glass",
                "Frosted glass",
                "Apply backdrop blur and a subtle frosted sheen to translucent surfaces and popovers.",
            )
            .indented()
            .disabled(sub_disabled),
            t.frosted_glass,
            |s, on, _| {
                s.update_settings(|cfg| cfg.transparency.frosted_glass = on);
            },
        )));
    }

    if matches("unfocused window multiplier transparency inactive") {
        let control = slider_field_el(
            state,
            look,
            "settings-unfocused-transparency",
            "Unfocused window multiplier",
            |s| &s.unfocused_multiplier,
            |s| &mut s.unfocused_multiplier,
            UNFOCUSED_SNAPS,
            sub_disabled,
            apply_unfocused_multiplier,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "unfocused-transparency",
                "Unfocused window multiplier",
                "Multiply transparency when a window is unfocused (higher is more see-through; 1.00× keeps it unchanged).",
            )
            .indented()
            .disabled(sub_disabled),
            control,
        )));
    }

    group_card(look, rows)
}

fn file_icons_section(state: &SettingsState, look: &Look, menu_layer: &mut Vec<El>) -> Option<El> {
    let current = state.settings.file_icon_colors;
    let choices = [
        ("Brand colors", FileIconColors::Brand),
        ("Theme accent", FileIconColors::Theme),
    ];
    let current_label = match current {
        FileIconColors::Brand => "Brand colors",
        FileIconColors::Theme => "Theme accent",
    };
    let menu = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("file-icon-colors"),
            title: Cow::Borrowed("File icon colors"),
            current: current_label.to_owned(),
            disabled: false,
            options: choices
                .into_iter()
                .map(|(label, mode)| {
                    ChoiceOption::new(label, current == mode, move |s, _| {
                        s.update_settings(|cfg| cfg.file_icon_colors = mode);
                    })
                })
                .collect(),
        },
        menu_layer,
    );
    group_card(
        look,
        vec![Some(option_row(
            look,
            RowSpec::new(
                "file-icon-colors",
                "File icon colors",
                "Brand colors use each file type's own palette; theme colors use the accent.",
            ),
            menu,
        ))],
    )
}

pub(super) fn apply_corner_roundness(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let pct = value.round().clamp(0.0, f64::from(CornerRoundness::MAX)) as u16;
    let next = CornerRoundness::new(pct);
    if state.settings.corner_roundness == next {
        return;
    }
    state.update_settings(|cfg| cfg.corner_roundness = next);
}

pub(super) fn apply_background_transparency(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let pct = normalized_surface_transparency(value.round().clamp(0.0, 100.0) as u8);
    if state.settings.transparency.background_transparency == pct {
        return;
    }
    state.update_settings(|cfg| cfg.transparency.background_transparency = pct);
}

pub(super) fn apply_raised_transparency(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let pct = normalized_surface_transparency(value.round().clamp(0.0, 100.0) as u8);
    if state.settings.transparency.raised_surface_transparency == pct {
        return;
    }
    state.update_settings(|cfg| cfg.transparency.raised_surface_transparency = pct);
}

pub(super) fn apply_unfocused_multiplier(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let mult = normalized_unfocused_multiplier(value);
    if (state.settings.transparency.unfocused_multiplier - mult).abs() < f64::EPSILON {
        return;
    }
    state.update_settings(|cfg| cfg.transparency.unfocused_multiplier = mult);
}

pub(super) fn apply_menu_backdrop_dim(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let pct = normalized_menu_backdrop_dim(value.round().clamp(0.0, 100.0) as u8);
    if state.look.menu_backdrop_dim == pct {
        return;
    }
    state.update_atmosphere_setting(
        |ov, preset| ov.set_menu_backdrop_dim(pct, preset),
        |cfg| cfg.menu_backdrop_dim = pct,
    );
}

pub(super) fn apply_scrollbar_hover_width(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let next = ScrollbarHoverWidth::new(value.round().max(0.0) as u32);
    if state.settings.scrollbar_hover_width == next {
        return;
    }
    state.update_settings(|cfg| cfg.scrollbar_hover_width = next);
}

pub(super) fn apply_glow_blur(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let next = normalized_effect_blur(value as f32, DEFAULT_GLOW_BLUR);
    if (state.look.effects.glow_blur - next).abs() < f32::EPSILON {
        return;
    }
    state.update_atmosphere_setting(
        |ov, preset| ov.set_glow_blur(next, preset),
        |cfg| cfg.glow_blur = next,
    );
}

pub(super) fn apply_glow_spread(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let next = normalized_effect_spread(value as f32, DEFAULT_GLOW_SPREAD);
    if (state.look.effects.glow_spread - next).abs() < f32::EPSILON {
        return;
    }
    state.update_atmosphere_setting(
        |ov, preset| ov.set_glow_spread(next, preset),
        |cfg| cfg.glow_spread = next,
    );
}

pub(super) fn apply_glow_offset_x(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let next = normalized_effect_offset(value as f32, DEFAULT_GLOW_OFFSET_X);
    if (state.look.effects.glow_offset_x - next).abs() < f32::EPSILON {
        return;
    }
    state.update_atmosphere_setting(
        |ov, preset| ov.set_glow_offset_x(next, preset),
        |cfg| cfg.glow_offset_x = next,
    );
}

pub(super) fn apply_glow_offset_y(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let next = normalized_effect_offset(value as f32, DEFAULT_GLOW_OFFSET_Y);
    if (state.look.effects.glow_offset_y - next).abs() < f32::EPSILON {
        return;
    }
    state.update_atmosphere_setting(
        |ov, preset| ov.set_glow_offset_y(next, preset),
        |cfg| cfg.glow_offset_y = next,
    );
}

pub(super) fn apply_shadow_blur(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let next = normalized_effect_blur(value as f32, DEFAULT_SHADOW_BLUR);
    if (state.look.effects.shadow_blur - next).abs() < f32::EPSILON {
        return;
    }
    state.update_atmosphere_setting(
        |ov, preset| ov.set_shadow_blur(next, preset),
        |cfg| cfg.shadow_blur = next,
    );
}

pub(super) fn apply_shadow_spread(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let next = normalized_effect_spread(value as f32, DEFAULT_SHADOW_SPREAD);
    if (state.look.effects.shadow_spread - next).abs() < f32::EPSILON {
        return;
    }
    state.update_atmosphere_setting(
        |ov, preset| ov.set_shadow_spread(next, preset),
        |cfg| cfg.shadow_spread = next,
    );
}

pub(super) fn apply_shadow_offset_x(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let next = normalized_effect_offset(value as f32, DEFAULT_SHADOW_OFFSET_X);
    if (state.look.effects.shadow_offset_x - next).abs() < f32::EPSILON {
        return;
    }
    state.update_atmosphere_setting(
        |ov, preset| ov.set_shadow_offset_x(next, preset),
        |cfg| cfg.shadow_offset_x = next,
    );
}

pub(super) fn apply_shadow_offset_y(state: &mut SettingsState, value: f64, _tx: &mut Tx) {
    let next = normalized_effect_offset(value as f32, DEFAULT_SHADOW_OFFSET_Y);
    if (state.look.effects.shadow_offset_y - next).abs() < f32::EPSILON {
        return;
    }
    state.update_atmosphere_setting(
        |ov, preset| ov.set_shadow_offset_y(next, preset),
        |cfg| cfg.shadow_offset_y = next,
    );
}
