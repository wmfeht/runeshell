use std::fs;

use super::*;

#[test]
fn loads_omarchy_theme_and_falls_back_cleanly_when_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    let theme_dir = current.join("theme");
    fs::create_dir_all(&theme_dir).expect("mkdir");

    // Absent files -> bundled fallback
    let fallback = ShellTheme::load_from_dir(&ThemeSource::OmarchyLive, &current);
    assert!(!fallback.from_omarchy);
    assert!(!fallback.id.is_empty());

    // Valid Omarchy Quattro theme
    fs::write(current.join("theme.name"), "mirai\n").expect("write slug");
    fs::write(
        theme_dir.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#071114\"\ndark_background = \"#050c0f\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\n",
    )
    .expect("write colors");

    let live = ShellTheme::load_from_dir(&ThemeSource::OmarchyLive, &current);
    assert!(live.from_omarchy);
    assert_eq!(live.id, "mirai");
    assert_eq!(live.name, "Mirai");
    assert!(!live.is_light);
}

#[test]
fn cycles_through_omarchy_and_bundled_themes() {
    let first = next_theme_source(&ThemeSource::OmarchyLive);
    assert!(matches!(first, ThemeSource::Bundled { .. }));

    let mut cursor = first.clone();
    let mut visited = 0usize;
    while cursor != ThemeSource::OmarchyLive && visited < 100 {
        cursor = next_theme_source(&cursor);
        visited += 1;
    }
    assert_eq!(cursor, ThemeSource::OmarchyLive);
    assert!(visited >= 1);
}

#[test]
fn load_from_dir_with_settings_honors_mode_variant_transparency_and_surface_effects() {
    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    let theme_dir = current.join("theme");
    fs::create_dir_all(&theme_dir).expect("mkdir");
    fs::write(current.join("theme.name"), "everforest\n").expect("write slug");
    fs::write(
        theme_dir.join("colors.toml"),
        r##"
mode = "dark"
background = "#2d353b"
dark_background = "#21272c"
foreground = "#d3c6aa"
accent = "#a7c080"
color1 = "#e67e80"
"##,
    )
    .expect("write colors");

    // 1. OmarchyVariant::Lighter vs Darker: Lighter keeps distinct bg_base vs layer_01.
    let darker = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::OmarchyLive,
        &current,
        &LauncherSettings::default(),
    );
    assert!(darker.from_omarchy);
    assert_eq!(darker.look.kit.c.bg_base, darker.look.kit.c.layer_01);

    let mut lighter_settings = LauncherSettings::default();
    lighter_settings.set_omarchy_variant("everforest", OmarchyVariant::Lighter);
    let lighter = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::OmarchyLive,
        &current,
        &lighter_settings,
    );
    assert!(lighter.from_omarchy);
    assert_ne!(lighter.look.kit.c.bg_base, lighter.look.kit.c.layer_01);

    // 2. Follow Omarchy turned off (ThemeMode::Theme) honors settings.theme even on OmarchyLive.
    let manual_settings = LauncherSettings {
        mode: ThemeMode::Theme,
        theme: "tokyo-night".to_owned(),
        corner_roundness: startmenu_style::CornerRoundness::new(150),
        element_glow: false,
        glow_blur: 32.0,
        glow_spread: 5.0,
        glow_offset_x: -2.0,
        glow_offset_y: 3.0,
        element_shadow: true,
        shadow_blur: 28.0,
        shadow_spread: -3.0,
        shadow_offset_x: 1.0,
        shadow_offset_y: 9.0,
        transparency: startmenu_style::TransparencySettings {
            enabled: true,
            background_transparency: 20,
            raised_surface_transparency: 10,
            frosted_glass: true,
            unfocused_multiplier: 1.25,
        },
        ..LauncherSettings::default()
    };
    let manual = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::OmarchyLive,
        &current,
        &manual_settings,
    );
    assert!(!manual.from_omarchy);
    assert_eq!(manual.id, "tokyo-night");
    assert!((manual.look.roundness - 1.5).abs() < 0.001);
    assert!((manual.look.round(10.0) - 15.0).abs() < 0.01);
    assert!((manual.look.kit.radius.md - strata_kit::shape::BASE_RADIUS.md * 1.5).abs() < 0.01);
    assert!(manual.look.transparency.enabled);
    assert!(manual.look.transparency.frosted_glass);
    assert!((manual.look.kit.c.bg_base.a - 0.80).abs() < 0.01);
    assert!(!manual.look.glow.on);
    assert!((manual.look.glow.radius - 32.0).abs() < f32::EPSILON);

    // 3. Explicit 0% corner_roundness squares every corner radius.
    let square_settings = LauncherSettings {
        corner_roundness: startmenu_style::CornerRoundness::SQUARE,
        ..LauncherSettings::default()
    };
    let square = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::OmarchyLive,
        &current,
        &square_settings,
    );
    assert_eq!(square.look.roundness, 0.0);
    assert_eq!(square.look.round(10.0), 0.0);
    assert_eq!(square.look.kit.radius.xs, 0.0);
    assert_eq!(square.look.kit.radius.sm, 0.0);
    assert_eq!(square.look.kit.radius.md, 0.0);
    assert_eq!(square.look.kit.radius.lg, 0.0);
    assert_eq!(square.look.kit.radius.xl, 0.0);

    assert!(!manual.effects.glow_on);
    assert!((manual.effects.glow_blur - 32.0).abs() < f32::EPSILON);
    assert!((manual.effects.glow_spread - 5.0).abs() < f32::EPSILON);
    assert!((manual.effects.glow_offset_x - (-2.0)).abs() < f32::EPSILON);
    assert!((manual.effects.glow_offset_y - 3.0).abs() < f32::EPSILON);
    assert!(manual.effects.shadow_on);
    assert!((manual.effects.shadow_blur - 28.0).abs() < f32::EPSILON);
    assert!((manual.effects.shadow_spread - (-3.0)).abs() < f32::EPSILON);
    assert!((manual.effects.shadow_offset_x - 1.0).abs() < f32::EPSILON);
    assert!((manual.effects.shadow_offset_y - 9.0).abs() < f32::EPSILON);
}

#[test]
fn service_hub_watches_launcher_settings_toml_and_reloads_shell_theme_live() {
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::{ServiceHub, ServiceSlice};

    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("cfg/shell.json");
    let shell_toml = dir.path().join("cfg/shell.toml");
    let theme_dir = dir.path().join("current");
    let settings_path = dir.path().join("omarchy-startmenu/settings.toml");
    fs::create_dir_all(theme_dir.join("theme")).expect("mkdir theme");
    fs::write(theme_dir.join("theme.name"), "mirai\n").expect("write slug");
    fs::write(
        theme_dir.join("theme/colors.toml"),
        "mode = \"dark\"\nbackground = \"#071114\"\ndark_background = \"#050c0f\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\n",
    )
    .expect("write colors");

    let hub = ServiceHub::with_explicit_paths_and_settings(
        ThemeSource::OmarchyLive,
        true,
        shell_json,
        shell_toml,
        theme_dir,
        Some(settings_path.clone()),
    );
    assert!(hub.snapshot().theme.effects.glow_on);
    assert!(!hub.snapshot().theme.effects.shadow_on);

    let (tx, rx) = mpsc::channel();
    hub.subscribe_slices(&[ServiceSlice::Theme], move |snap| {
        let _ = tx.send((
            snap.theme.effects.glow_on,
            snap.theme.effects.glow_blur,
            snap.theme.effects.shadow_on,
            snap.theme.effects.shadow_offset_y,
        ));
    });
    hub.start();

    let updated = LauncherSettings {
        element_glow: false,
        glow_blur: 26.0,
        element_shadow: true,
        shadow_offset_y: 11.0,
        ..LauncherSettings::default()
    };
    updated.save_to(&settings_path).expect("save settings.toml");

    let (glow_on, glow_blur, shadow_on, shadow_offset_y) = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("inotify settings.toml reload");
    assert!(!glow_on);
    assert!((glow_blur - 26.0).abs() < f32::EPSILON);
    assert!(shadow_on);
    assert!((shadow_offset_y - 11.0).abs() < f32::EPSILON);

    // Transient truncated/malformed settings.toml must NOT flash default theme or trigger reload.
    fs::write(&settings_path, "element_glow = \"unterminated").expect("write malformed toml");
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "malformed settings.toml must not trigger reload or flash defaults"
    );
    let preserved = hub.snapshot().theme.effects;
    assert!(!preserved.glow_on);
    assert!((preserved.glow_blur - 26.0).abs() < f32::EPSILON);
    assert!(preserved.shadow_on);
    assert!((preserved.shadow_offset_y - 11.0).abs() < f32::EPSILON);

    // Subsequent valid write recovers and reloads cleanly.
    let recovered = LauncherSettings {
        element_glow: true,
        glow_blur: 30.0,
        element_shadow: true,
        shadow_offset_y: 8.0,
        ..LauncherSettings::default()
    };
    recovered
        .save_to(&settings_path)
        .expect("save recovered settings.toml");
    let (glow_on, glow_blur, shadow_on, shadow_offset_y) = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("inotify reload after valid recovery");
    assert!(glow_on);
    assert!((glow_blur - 30.0).abs() < f32::EPSILON);
    assert!(shadow_on);
    assert!((shadow_offset_y - 8.0).abs() < f32::EPSILON);
}

#[test]
fn shell_theme_reflects_panel_border_modes_and_scrollbar_hover_width() {
    use startmenu_style::{LiveHyprlandBorder, ScrollbarHoverWidth};

    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    let theme_dir = current.join("theme");
    fs::create_dir_all(&theme_dir).expect("mkdir");
    fs::write(current.join("theme.name"), "mirai\n").expect("write slug");
    fs::write(
        theme_dir.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#071114\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\nhyprland_active_border = \"#3ee0e8 #f2751a 45deg\"\n",
    )
    .expect("write colors");

    // 1. Default settings on Omarchy theme: panel_border=true, hyprland_border=true, hover_width=8.
    let default_theme = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::OmarchyLive,
        &current,
        &LauncherSettings::default(),
    );
    assert!(default_theme.effects.panel_border);
    assert!(default_theme.effects.panel_border_color.is_some());
    assert!(default_theme.effects.panel_border_width.is_some());
    assert_eq!(default_theme.look.slots.scroll.hover_width, Some(8.0));

    // 2. Live Hyprland border snapshot overrides color & width when panel_border && hyprland_border.
    let live = LiveHyprlandBorder {
        gradient: Some("ffff0000 ff0000ff 45deg".to_owned()),
        int_color: None,
        border_size: Some(3),
    };
    let custom_scroll = LauncherSettings {
        panel_border: true,
        hyprland_border: true,
        scrollbar_expand_on_hover: true,
        scrollbar_hover_width: ScrollbarHoverWidth::new(14),
        ..LauncherSettings::default()
    };
    let with_live = ShellTheme::load_from_dir_with_settings_and_hyprland(
        &ThemeSource::OmarchyLive,
        &current,
        &custom_scroll,
        Some(&live),
    );
    assert!(with_live.effects.panel_border);
    let live_color = with_live
        .effects
        .panel_border_color
        .expect("live border color");
    assert!(live_color.r > 0.95 && live_color.g < 0.05 && live_color.b < 0.05);
    assert_eq!(with_live.effects.panel_border_width, Some(3.0));
    assert_eq!(with_live.look.slots.scroll.hover_width, Some(14.0));

    // 3. Bundled theme without live Hyprland border falls back to look.kit.c.border_active width 2.0.
    let bundled_hypr = LauncherSettings {
        mode: ThemeMode::Theme,
        theme: "tokyo-night".to_owned(),
        panel_border: true,
        hyprland_border: true,
        ..LauncherSettings::default()
    };
    let bundled_theme =
        ShellTheme::load_from_dir_with_settings(&ThemeSource::OmarchyLive, &current, &bundled_hypr);
    assert!(bundled_theme.effects.panel_border);
    assert_eq!(
        bundled_theme.effects.panel_border_color,
        Some(bundled_theme.look.kit.c.border_active)
    );
    assert_eq!(bundled_theme.effects.panel_border_width, Some(2.0));

    // 4. panel_border=true && hyprland_border=false -> panel_border true, no Hyprland override.
    let subtle = LauncherSettings {
        panel_border: true,
        hyprland_border: false,
        scrollbar_expand_on_hover: false,
        scrollbar_hover_width: ScrollbarHoverWidth::new(20),
        ..LauncherSettings::default()
    };
    let subtle_theme =
        ShellTheme::load_from_dir_with_settings(&ThemeSource::OmarchyLive, &current, &subtle);
    assert!(subtle_theme.effects.panel_border);
    assert!(subtle_theme.effects.panel_border_color.is_none());
    assert!(subtle_theme.effects.panel_border_width.is_none());
    assert_eq!(subtle_theme.look.slots.scroll.hover_width, None);

    // 5. panel_border=false disables panel border completely even when live Hyprland border exists.
    let disabled = LauncherSettings {
        panel_border: false,
        hyprland_border: true,
        ..LauncherSettings::default()
    };
    let disabled_theme = ShellTheme::load_from_dir_with_settings_and_hyprland(
        &ThemeSource::OmarchyLive,
        &current,
        &disabled,
        Some(&live),
    );
    assert!(!disabled_theme.effects.panel_border);
    assert!(disabled_theme.effects.panel_border_color.is_none());
    assert!(disabled_theme.effects.panel_border_width.is_none());
    assert!(disabled_theme.hyprland_border.is_none());
}

#[test]
fn shell_theme_preserves_multi_stop_hyprland_border_and_menu_backdrop_dim() {
    use startmenu_style::{LiveHyprlandBorder, color::Rgba8};

    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    let theme_dir = current.join("theme");
    fs::create_dir_all(&theme_dir).expect("mkdir");
    fs::write(current.join("theme.name"), "mirai\n").expect("write slug");
    let colors = r##"
mode = "dark"
background = "#071114"
dark_background = "#050c0f"
foreground = "#cde3e0"
accent = "#3ee0e8"
hyprland_active_border = "#3ee0e8 #27b2b9 #108389 #914208 #c25c11 #f2751a 45deg"
"##;
    fs::write(theme_dir.join("colors.toml"), colors).expect("write colors");

    // 1. Multi-stop angled gradient preserved from colors.toml + clamped menu_backdrop_dim.
    let settings = LauncherSettings {
        panel_border: true,
        hyprland_border: true,
        menu_backdrop_dim: 150, // clamps to 100
        ..LauncherSettings::default()
    };
    let theme =
        ShellTheme::load_from_dir_with_settings(&ThemeSource::OmarchyLive, &current, &settings);
    assert_eq!(theme.menu_backdrop_dim, 100);
    let border = theme
        .hyprland_border
        .as_ref()
        .expect("multi-stop hyprland_border");
    assert!(border.is_gradient());
    assert_eq!(border.colors.len(), 6);
    assert_eq!(border.colors[0], Rgba8::rgb(0x3e, 0xe0, 0xe8));
    assert_eq!(border.colors[5], Rgba8::rgb(0xf2, 0x75, 0x1a));
    assert!((border.angle_deg - 45.0).abs() < 0.001);

    // 2. Live Hyprland multi-stop gradient overrides colors.toml and preserves stops/angle/width.
    let live = LiveHyprlandBorder {
        gradient: Some("ff112233 ff445566 ff778899 120deg".to_owned()),
        int_color: None,
        border_size: Some(4),
    };
    let dim_settings = LauncherSettings {
        panel_border: true,
        hyprland_border: true,
        menu_backdrop_dim: 42,
        ..LauncherSettings::default()
    };
    let with_live = ShellTheme::load_from_dir_with_settings_and_hyprland(
        &ThemeSource::OmarchyLive,
        &current,
        &dim_settings,
        Some(&live),
    );
    assert_eq!(with_live.menu_backdrop_dim, 42);
    let live_border = with_live
        .hyprland_border
        .as_ref()
        .expect("live multi-stop border");
    assert!(live_border.is_gradient());
    assert_eq!(live_border.colors.len(), 3);
    assert_eq!(live_border.colors[0], Rgba8::rgb(0x11, 0x22, 0x33));
    assert_eq!(live_border.colors[2], Rgba8::rgb(0x77, 0x88, 0x99));
    assert!((live_border.angle_deg - 120.0).abs() < 0.001);
    assert!((live_border.width - 4.0).abs() < 0.001);

    // 3. Disabling hyprland_border yields None while preserving menu_backdrop_dim.
    let no_hypr = LauncherSettings {
        panel_border: true,
        hyprland_border: false,
        menu_backdrop_dim: 25,
        ..LauncherSettings::default()
    };
    let subtle = ShellTheme::load_from_dir_with_settings_and_hyprland(
        &ThemeSource::OmarchyLive,
        &current,
        &no_hypr,
        Some(&live),
    );
    assert!(subtle.hyprland_border.is_none());
    assert_eq!(subtle.menu_backdrop_dim, 25);

    // 4. In-memory preview constructor preserves full multi-stop gradient without disk access.
    let preview = ShellTheme::from_omarchy_colors_toml("mirai", colors, &dim_settings, None)
        .expect("preview theme");
    assert_eq!(preview.id, "mirai");
    assert_eq!(preview.menu_backdrop_dim, 42);
    let preview_border = preview
        .hyprland_border
        .as_ref()
        .expect("preview multi-stop border");
    assert_eq!(preview_border.colors.len(), 6);
}

#[test]
fn omarchy_theme_swaps_and_preview_sync_curated_atmosphere_presets_and_namespaces() {
    use startmenu_style::{AtmosphereOverrides, color::Rgba8};

    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    let theme_dir = current.join("theme");
    fs::create_dir_all(&theme_dir).expect("mkdir");

    let presets_on = LauncherSettings::fresh_user_defaults();

    // 1. Mirai: Signature Rain Glow (cyan glow, bar glow, deep shadow, 42% dim, 34px bar bleed)
    let mirai_toml = r##"
mode = "dark"
background = "#071114"
dark_background = "#050c0f"
foreground = "#cde3e0"
accent = "#3ee0e8"
hyprland_active_border = "#3ee0e8 #27b2b9 #108389 #914208 #c25c11 #f2751a 45deg"
"##;
    fs::write(current.join("theme.name"), "mirai\n").expect("write mirai slug");
    fs::write(theme_dir.join("colors.toml"), mirai_toml).expect("write mirai colors");
    let mirai =
        ShellTheme::load_from_dir_with_settings(&ThemeSource::OmarchyLive, &current, &presets_on);
    assert!(mirai.effects.glow_on);
    assert!(mirai.effects.bar_glow);
    assert!(mirai.effects.shadow_on);
    assert!(mirai.effects.bar_border);
    assert_eq!(
        mirai.effects.glow_color,
        Rgba8::rgb(0x3e, 0xe0, 0xe8).color()
    );
    assert!((mirai.look.glow.opacity - 0.24).abs() < f32::EPSILON);
    assert_eq!(mirai.effects.for_bar().max_bleed_px(), 34.0);
    assert_eq!(mirai.menu_backdrop_dim, 42);
    assert!(mirai.hyprland_border.is_some());

    // 2. Everforest: Organic Depth (glow off, tighter shadow + bar shadow on, 36% dim)
    fs::write(current.join("theme.name"), "everforest\n").expect("write everforest slug");
    fs::write(
        theme_dir.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#2d353b\"\ndark_background = \"#21272c\"\nforeground = \"#d3c6aa\"\naccent = \"#7fbbb3\"\n",
    )
    .expect("write everforest colors");
    let everforest =
        ShellTheme::load_from_dir_with_settings(&ThemeSource::OmarchyLive, &current, &presets_on);
    assert!(!everforest.effects.glow_on);
    assert!(!everforest.look.glow.on);
    assert!(everforest.effects.shadow_on);
    assert!(everforest.effects.bar_shadow);
    assert!(everforest.effects.for_bar().shadow_on);
    assert!((everforest.effects.shadow_blur - 16.0).abs() < f32::EPSILON);
    assert!((everforest.effects.shadow_spread - -1.0).abs() < f32::EPSILON);
    assert!((everforest.effects.shadow_offset_y - 5.0).abs() < f32::EPSILON);
    assert_eq!(everforest.menu_backdrop_dim, 36);
    assert!(everforest.hyprland_border.is_some());

    // 3. Catppuccin Latte: Airy Daylight (glow off, soft light shadow, 18% dim, 0px bar bleed)
    fs::write(current.join("theme.name"), "catppuccin-latte\n").expect("write latte slug");
    fs::write(
        theme_dir.join("colors.toml"),
        "mode = \"light\"\nbackground = \"#eff1f5\"\nforeground = \"#4c4f69\"\naccent = \"#1e66f5\"\n",
    )
    .expect("write latte colors");
    let latte =
        ShellTheme::load_from_dir_with_settings(&ThemeSource::OmarchyLive, &current, &presets_on);
    assert!(latte.is_light);
    assert!(!latte.effects.glow_on);
    assert!(latte.effects.shadow_on);
    assert_eq!(latte.effects.for_bar().max_bleed_px(), 0.0);
    assert_eq!(latte.menu_backdrop_dim, 18);

    // 4. Vantablack: Minimal Matte OLED flat (glow off, shadow off, hyprland_border off, 50% dim)
    fs::write(current.join("theme.name"), "vantablack\n").expect("write vantablack slug");
    fs::write(
        theme_dir.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#000000\"\nforeground = \"#ffffff\"\naccent = \"#8d8d8d\"\n",
    )
    .expect("write vantablack colors");
    let vanta =
        ShellTheme::load_from_dir_with_settings(&ThemeSource::OmarchyLive, &current, &presets_on);
    assert!(!vanta.effects.glow_on);
    assert!(!vanta.effects.shadow_on);
    assert!(vanta.effects.panel_border);
    assert!(vanta.hyprland_border.is_none());
    assert_eq!(vanta.menu_backdrop_dim, 50);

    // 5. Namespace collision guard: Omarchy light `rose-pine` vs Strata bundled dark `rose-pine`
    fs::write(current.join("theme.name"), "rose-pine\n").expect("write rose-pine slug");
    fs::write(
        theme_dir.join("colors.toml"),
        "mode = \"light\"\nbackground = \"#faf4ed\"\nforeground = \"#575279\"\naccent = \"#56949f\"\n",
    )
    .expect("write rose-pine colors");
    let omarchy_rp =
        ShellTheme::load_from_dir_with_settings(&ThemeSource::OmarchyLive, &current, &presets_on);
    assert!(omarchy_rp.is_light);
    assert!(!omarchy_rp.effects.glow_on);
    assert_eq!(omarchy_rp.menu_backdrop_dim, 16);

    let strata_rp = ShellTheme::load_from_dir_with_settings(
        &ThemeSource::Bundled {
            id: "rose-pine".to_owned(),
        },
        &current,
        &presets_on,
    );
    assert!(!strata_rp.is_light);
    assert!(strata_rp.effects.glow_on);
    assert_eq!(strata_rp.menu_backdrop_dim, 36);

    // 6. Live preview (`from_omarchy_colors_toml`) previews Mirai's full atmosphere in memory
    let preview = ShellTheme::from_omarchy_colors_toml("mirai", mirai_toml, &presets_on, None)
        .expect("mirai preview");
    assert!(preview.effects.glow_on);
    assert!(preview.effects.bar_glow);
    assert!(preview.effects.shadow_on);
    assert_eq!(preview.menu_backdrop_dim, 42);
    assert_eq!(preview.effects.for_bar().max_bleed_px(), 34.0);

    // 7. Sparse override disables panel_border while keeping Mirai's curated glow & dim
    let with_override = LauncherSettings {
        theme_effect_presets: true,
        atmosphere_overrides: AtmosphereOverrides {
            panel_border: Some(false),
            ..AtmosphereOverrides::default()
        },
        ..LauncherSettings::default()
    };
    let mirai_no_border =
        ShellTheme::from_omarchy_colors_toml("mirai", mirai_toml, &with_override, None)
            .expect("mirai override preview");
    assert!(!mirai_no_border.effects.panel_border);
    assert!(mirai_no_border.hyprland_border.is_none());
    assert!(mirai_no_border.effects.glow_on);
    assert_eq!(mirai_no_border.menu_backdrop_dim, 42);
}

#[test]
fn may_use_hyprland_border_honors_presets_and_overrides() {
    use startmenu_style::AtmosphereOverrides;

    // 1. Presets enabled with flat fields both false still permits live Hyprland IPC queries.
    let preset_flat_off = LauncherSettings {
        theme_effect_presets: true,
        panel_border: false,
        hyprland_border: false,
        ..LauncherSettings::default()
    };
    assert!(may_use_hyprland_border(&preset_flat_off));

    // 2. Explicit `panel_border = Some(false)` override disables Hyprland IPC queries.
    let panel_override_off = LauncherSettings {
        theme_effect_presets: true,
        atmosphere_overrides: AtmosphereOverrides {
            panel_border: Some(false),
            ..AtmosphereOverrides::default()
        },
        ..LauncherSettings::default()
    };
    assert!(!may_use_hyprland_border(&panel_override_off));

    // 3. Explicit `hyprland_border = Some(false)` override disables Hyprland IPC queries.
    let hypr_override_off = LauncherSettings {
        theme_effect_presets: true,
        atmosphere_overrides: AtmosphereOverrides {
            hyprland_border: Some(false),
            ..AtmosphereOverrides::default()
        },
        ..LauncherSettings::default()
    };
    assert!(!may_use_hyprland_border(&hypr_override_off));

    // 4. Manual mode (`theme_effect_presets = false`) relies strictly on flat fields.
    assert!(may_use_hyprland_border(&LauncherSettings {
        theme_effect_presets: false,
        panel_border: true,
        hyprland_border: true,
        ..LauncherSettings::default()
    }));
    assert!(!may_use_hyprland_border(&LauncherSettings {
        theme_effect_presets: false,
        panel_border: false,
        hyprland_border: true,
        ..LauncherSettings::default()
    }));
    assert!(!may_use_hyprland_border(&LauncherSettings {
        theme_effect_presets: false,
        panel_border: true,
        hyprland_border: false,
        ..LauncherSettings::default()
    }));
}

#[test]
fn look_and_shell_theme_resolve_identical_atmosphere_across_namespaces() {
    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    let theme_dir = current.join("theme");
    fs::create_dir_all(&theme_dir).expect("mkdir");

    let assert_atmosphere_parity =
        |label: &str, look: &startmenu_style::Look, shell: &ShellTheme| {
            let a = &look.effects;
            let b = &shell.effects;
            assert_eq!(a.glow_on, b.glow_on, "{label}: glow_on");
            assert_eq!(a.glow_color, b.glow_color, "{label}: glow_color");
            assert!(
                (a.glow_opacity - b.glow_opacity).abs() < f32::EPSILON,
                "{label}: glow_opacity"
            );
            assert!(
                (a.glow_blur - b.glow_blur).abs() < f32::EPSILON,
                "{label}: glow_blur"
            );
            assert!(
                (a.glow_spread - b.glow_spread).abs() < f32::EPSILON,
                "{label}: glow_spread"
            );
            assert!(
                (a.glow_offset_x - b.glow_offset_x).abs() < f32::EPSILON,
                "{label}: glow_offset_x"
            );
            assert!(
                (a.glow_offset_y - b.glow_offset_y).abs() < f32::EPSILON,
                "{label}: glow_offset_y"
            );
            assert_eq!(a.bar_glow, b.bar_glow, "{label}: bar_glow");
            assert_eq!(a.shadow_on, b.shadow_on, "{label}: shadow_on");
            assert_eq!(a.shadow_color, b.shadow_color, "{label}: shadow_color");
            assert!(
                (a.shadow_opacity - b.shadow_opacity).abs() < f32::EPSILON,
                "{label}: shadow_opacity"
            );
            assert!(
                (a.shadow_blur - b.shadow_blur).abs() < f32::EPSILON,
                "{label}: shadow_blur"
            );
            assert!(
                (a.shadow_spread - b.shadow_spread).abs() < f32::EPSILON,
                "{label}: shadow_spread"
            );
            assert!(
                (a.shadow_offset_x - b.shadow_offset_x).abs() < f32::EPSILON,
                "{label}: shadow_offset_x"
            );
            assert!(
                (a.shadow_offset_y - b.shadow_offset_y).abs() < f32::EPSILON,
                "{label}: shadow_offset_y"
            );
            assert_eq!(a.bar_shadow, b.bar_shadow, "{label}: bar_shadow");
            assert_eq!(a.bar_border, b.bar_border, "{label}: bar_border");
            assert_eq!(a.panel_border, b.panel_border, "{label}: panel_border");
            assert_eq!(
                a.panel_border_color.is_some(),
                b.panel_border_color.is_some(),
                "{label}: panel_border_color presence"
            );
            assert_eq!(
                look.menu_backdrop_dim, shell.menu_backdrop_dim,
                "{label}: menu_backdrop_dim"
            );
        };

    // 1. Omarchy namespace parity: mirai, lumon, rose-pine (light), vantablack
    let omarchy_cases = [
        (
            "mirai",
            "mode = \"dark\"\nbackground = \"#071114\"\ndark_background = \"#050c0f\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\nhyprland_active_border = \"#3ee0e8 #f2751a 45deg\"\n",
        ),
        (
            "lumon",
            "mode = \"dark\"\nbackground = \"#16242d\"\ndark_background = \"#101b21\"\nforeground = \"#d6e2ee\"\naccent = \"#8bc9eb\"\n",
        ),
        (
            "rose-pine",
            "mode = \"light\"\nbackground = \"#faf4ed\"\ndark_background = \"#ede7e1\"\nforeground = \"#575279\"\naccent = \"#56949f\"\n",
        ),
        (
            "vantablack",
            "mode = \"dark\"\nbackground = \"#000000\"\nforeground = \"#ffffff\"\naccent = \"#8d8d8d\"\n",
        ),
    ];
    let omarchy_settings = LauncherSettings::fresh_user_defaults();
    for (slug, toml_str) in omarchy_cases {
        fs::write(current.join("theme.name"), format!("{slug}\n")).expect("write slug");
        fs::write(theme_dir.join("colors.toml"), toml_str).expect("write colors");
        let look = startmenu_style::Look::resolve(&omarchy_settings, Some((slug, toml_str)), true);
        let shell = ShellTheme::load_from_dir_with_settings(
            &ThemeSource::OmarchyLive,
            &current,
            &omarchy_settings,
        );
        assert_atmosphere_parity(&format!("omarchy/{slug}"), &look, &shell);
    }

    // 2. Strata namespace parity: rose-pine (dark), outrun-dark
    for id in ["rose-pine", "outrun-dark"] {
        let strata_settings = LauncherSettings {
            mode: ThemeMode::Theme,
            theme: id.to_owned(),
            ..LauncherSettings::fresh_user_defaults()
        };
        let look = startmenu_style::Look::resolve(&strata_settings, None, true);
        let shell = ShellTheme::load_from_dir_with_settings(
            &ThemeSource::OmarchyLive,
            &current,
            &strata_settings,
        );
        assert_atmosphere_parity(&format!("strata/{id}"), &look, &shell);
    }
}
