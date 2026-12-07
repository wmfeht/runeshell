use std::time::{Duration, Instant};

use startmenu_style::{LauncherSettings, SurfaceEffects, TransparencySettings};

use super::*;
use crate::{ServiceHub, ThemeSource};

fn find_hokum_binary() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH")
        && let Some(found) = std::env::split_paths(&path_var)
            .map(|dir| dir.join("hokum"))
            .find(|p| p.is_file())
    {
        return Some(found);
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/bin/hokum"))
        .filter(|p| p.is_file())
}

fn wait_for_file_content(path: &Path, expected_substr: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(content) = std::fs::read_to_string(path)
            && content.contains(expected_substr)
        {
            return content;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {} to contain `{expected_substr}`",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn parses_hokum_dnd_json_lines() {
    assert_eq!(parse_dnd_json_line("{\"dnd\":true}\n"), Some(true));
    assert_eq!(parse_dnd_json_line("{\"dnd\":false}"), Some(false));
    assert_eq!(parse_dnd_json_line(""), None);
    assert_eq!(parse_dnd_json_line("not json"), None);
}

#[test]
fn parses_control_center_sections() {
    assert_eq!(
        HokumSection::parse("notifications"),
        Some(HokumSection::Notifications)
    );
    assert_eq!(HokumSection::parse("sound"), Some(HokumSection::Sound));
    assert_eq!(HokumSection::parse("volume"), Some(HokumSection::Sound));
    assert_eq!(HokumSection::parse("bt"), Some(HokumSection::Bluetooth));
    assert_eq!(
        HokumSection::parse("bluetooth"),
        Some(HokumSection::Bluetooth)
    );
    assert_eq!(HokumSection::parse("unknown"), None);
}

#[test]
fn reports_unavailable_when_binary_absent() {
    let client = HokumClient::from_path(None);
    assert!(!client.is_available());
    assert_eq!(client.snapshot(), HokumSnapshot::unavailable());
    assert!(client.toggle_dnd().is_err());
    assert!(client.open(HokumSection::Sound).is_err());
}

#[test]
fn maps_surface_effects_to_all_four_hokum_shadow_tokens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = SurfaceEffects {
        glow_on: false,
        shadow_on: false,
        shadow_blur: 16.0,
        shadow_spread: 0.0,
        shadow_offset_y: 6.0,
        ..crate::theme::ShellTheme::load_from_dir(&ThemeSource::OmarchyLive, dir.path()).effects
    };

    // 1. Flat: both glow and shadow disabled (even with large shadow metrics)
    assert_eq!(
        hokum_shadow_token(&SurfaceEffects {
            shadow_blur: 40.0,
            shadow_offset_y: 16.0,
            shadow_spread: 8.0,
            ..base
        }),
        "flat"
    );

    // 2. Soft: shadow enabled below deep thresholds
    assert_eq!(
        hokum_shadow_token(&SurfaceEffects {
            shadow_on: true,
            shadow_blur: 23.9,
            shadow_offset_y: -9.9,
            shadow_spread: 3.9,
            ..base
        }),
        "soft"
    );

    // 3. Deep: shadow enabled and any deep threshold met
    assert_eq!(
        hokum_shadow_token(&SurfaceEffects {
            shadow_on: true,
            shadow_blur: 24.0,
            shadow_offset_y: 0.0,
            shadow_spread: 0.0,
            ..base
        }),
        "deep"
    );
    assert_eq!(
        hokum_shadow_token(&SurfaceEffects {
            shadow_on: true,
            shadow_blur: 8.0,
            shadow_offset_y: 10.0,
            shadow_spread: 0.0,
            ..base
        }),
        "deep"
    );
    assert_eq!(
        hokum_shadow_token(&SurfaceEffects {
            shadow_on: true,
            shadow_blur: 8.0,
            shadow_offset_y: -10.0,
            shadow_spread: 0.0,
            ..base
        }),
        "deep"
    );
    assert_eq!(
        hokum_shadow_token(&SurfaceEffects {
            shadow_on: true,
            shadow_blur: 8.0,
            shadow_offset_y: 2.0,
            shadow_spread: 4.0,
            ..base
        }),
        "deep"
    );

    // 4. Glow: glow_on takes precedence over flat/soft/deep shadow settings
    assert_eq!(
        hokum_shadow_token(&SurfaceEffects {
            glow_on: true,
            shadow_on: false,
            ..base
        }),
        "glow"
    );
    assert_eq!(
        hokum_shadow_token(&SurfaceEffects {
            glow_on: true,
            shadow_on: true,
            shadow_blur: 32.0,
            ..base
        }),
        "glow"
    );
}

#[test]
fn renders_all_four_shadow_modes_and_validates_with_hokum_check_when_available() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client = HokumClient::from_paths(None, Some(dir.path().to_path_buf()));
    let hokum_bin = find_hokum_binary();

    let cases: [(&str, LauncherSettings); 4] = [
        (
            "flat",
            LauncherSettings {
                element_glow: false,
                element_shadow: false,
                ..LauncherSettings::default()
            },
        ),
        (
            "soft",
            LauncherSettings {
                element_glow: false,
                element_shadow: true,
                shadow_blur: 14.0,
                shadow_offset_y: 4.0,
                shadow_spread: 0.0,
                ..LauncherSettings::default()
            },
        ),
        (
            "deep",
            LauncherSettings {
                element_glow: false,
                element_shadow: true,
                shadow_blur: 28.0,
                shadow_offset_y: 12.0,
                shadow_spread: 4.0,
                ..LauncherSettings::default()
            },
        ),
        (
            "glow",
            LauncherSettings {
                element_glow: true,
                element_shadow: true,
                ..LauncherSettings::default()
            },
        ),
    ];

    for (expected_shadow, settings) in cases {
        let theme = crate::theme::ShellTheme::load_from_dir_with_settings(
            &ThemeSource::OmarchyLive,
            dir.path(),
            &settings,
        );
        let kdl = render_theme_kdl(&theme);
        assert!(
            kdl.contains(&format!("shadow \"{expected_shadow}\"")),
            "expected shadow \"{expected_shadow}\" in rendered KDL:\n{kdl}"
        );

        client.sync_theme(&theme).expect("sync theme");
        let kdl_path = dir.path().join("hokum/themes/runeshell.kdl");
        let written = std::fs::read_to_string(&kdl_path).expect("read kdl");
        assert_eq!(written, kdl);

        if let Some(ref bin) = hokum_bin {
            let out = Command::new(bin)
                .arg("check")
                .arg(&kdl_path)
                .env("XDG_CONFIG_HOME", dir.path())
                .stdin(Stdio::null())
                .output()
                .expect("run hokum check");
            assert!(
                out.status.success(),
                "hokum check rejected `{expected_shadow}` theme:\nstdout: {}\nstderr: {}\nkdl:\n{kdl}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
        }
    }
}

#[test]
fn render_theme_kdl_honors_transparency_enabled_for_card_fill_alpha() {
    let dir = tempfile::tempdir().expect("tempdir");

    let opaque_settings = LauncherSettings {
        transparency: TransparencySettings {
            enabled: false,
            ..TransparencySettings::default()
        },
        ..LauncherSettings::default()
    };
    let opaque_theme = crate::theme::ShellTheme::load_from_dir_with_settings(
        &ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        dir.path(),
        &opaque_settings,
    );
    let opaque_c = opaque_theme.look.kit.c.bg_base;
    let expected_opaque_fill = rgba_hex(opaque_c.r, opaque_c.g, opaque_c.b, 0.98);
    let opaque_kdl = render_theme_kdl(&opaque_theme);
    assert!(
        opaque_kdl.contains(&format!("fill \"{expected_opaque_fill}\"")),
        "expected opaque fill `{expected_opaque_fill}` in:\n{opaque_kdl}"
    );

    let transparent_settings = LauncherSettings {
        transparency: TransparencySettings {
            enabled: true,
            background_transparency: 28,
            ..TransparencySettings::default()
        },
        ..LauncherSettings::default()
    };
    let transparent_theme = crate::theme::ShellTheme::load_from_dir_with_settings(
        &ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        dir.path(),
        &transparent_settings,
    );
    let trans_c = transparent_theme.look.kit.c.bg_base;
    let trans_alpha = transparent_theme.look.transparency.overlay_color(trans_c).a;
    let expected_transparent_fill = rgba_hex(trans_c.r, trans_c.g, trans_c.b, trans_alpha);
    let transparent_kdl = render_theme_kdl(&transparent_theme);
    assert!(
        transparent_kdl.contains(&format!("fill \"{expected_transparent_fill}\"")),
        "expected transparent fill `{expected_transparent_fill}` in:\n{transparent_kdl}"
    );
    assert_ne!(expected_opaque_fill, expected_transparent_fill);
}

#[test]
fn renders_and_syncs_strata_matched_hokum_kdl_theme() {
    let dir = tempfile::tempdir().expect("tempdir");
    let theme = crate::theme::ShellTheme::load_from_dir(
        &crate::theme::ThemeSource::OmarchyLive,
        dir.path(),
    );

    let kdl = render_theme_kdl(&theme);
    assert!(kdl.contains("name \"RuneShell\""));
    assert!(kdl.contains("width 340"));
    assert!(kdl.contains("font \"mono\""));
    assert!(kdl.contains("template \"card\""));
    assert!(kdl.contains("rule urgency=\"critical\""));

    let client = HokumClient::from_paths(None, Some(dir.path().to_path_buf()));
    client.sync_theme(&theme).expect("sync theme");
    let written =
        std::fs::read_to_string(dir.path().join("hokum/themes/runeshell.kdl")).expect("read kdl");
    assert_eq!(written, kdl);
}

#[test]
fn service_hub_hokum_theme_sync_toggle_gates_and_writes_immediately_on_enable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("cfg/shell.json");
    let shell_toml = dir.path().join("cfg/shell.toml");
    let theme_dir = dir.path().join("current");
    let hokum_cfg = dir.path().join("hokum-cfg");
    let kdl_path = hokum_cfg.join("hokum/themes/runeshell.kdl");

    let hub = ServiceHub::with_explicit_paths_and_hokum_config_home(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        shell_toml,
        theme_dir,
        None,
        Some(hokum_cfg),
    );

    // Sync defaults to enabled.
    assert!(hub.hokum_theme_sync());

    // Disabling prevents theme switches & reloads from writing runeshell.kdl.
    hub.set_hokum_theme_sync(false);
    assert!(!hub.hokum_theme_sync());
    hub.reload_theme();
    hub.set_theme_source(ThemeSource::Bundled {
        id: "catppuccin-mocha".to_owned(),
    });
    // Drain blocking pool briefly and ensure nothing was written.
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        !kdl_path.exists(),
        "runeshell.kdl must not be written while hokum_theme_sync is disabled"
    );

    // Re-enabling immediately writes runeshell.kdl for the current active theme.
    hub.set_hokum_theme_sync(true);
    assert!(hub.hokum_theme_sync());
    let active_id = hub.snapshot().theme.id;
    let written =
        wait_for_file_content(&kdl_path, &format!("`{active_id}`"), Duration::from_secs(2));
    assert!(written.contains("name \"RuneShell\""));

    // Subsequent theme switches continue syncing live while enabled.
    hub.set_theme_source(ThemeSource::Bundled {
        id: "tokyo-night".to_owned(),
    });
    let next_id = hub.snapshot().theme.id;
    let updated = wait_for_file_content(&kdl_path, &format!("`{next_id}`"), Duration::from_secs(2));
    assert!(updated.contains("name \"RuneShell\""));

    // Rapid consecutive theme switches always settle on the newest theme without stale overwrites.
    for id in [
        "catppuccin-mocha",
        "tokyo-night",
        "catppuccin-mocha",
        "tokyo-night",
        "catppuccin-mocha",
    ] {
        hub.set_theme_source(ThemeSource::Bundled { id: id.to_owned() });
    }
    let final_id = hub.snapshot().theme.id;
    let settled =
        wait_for_file_content(&kdl_path, &format!("`{final_id}`"), Duration::from_secs(2));
    // Give any earlier queued tasks time to finish and verify they did not overwrite the latest theme.
    std::thread::sleep(Duration::from_millis(80));
    let reread = std::fs::read_to_string(&kdl_path).expect("reread runeshell.kdl");
    assert_eq!(reread, settled);
    assert!(reread.contains(&format!("`{final_id}`")));

    hub.stop();
}

#[test]
fn sync_theme_cleans_up_temp_file_on_failed_rename() {
    let dir = tempfile::tempdir().expect("tempdir");
    let themes_dir = dir.path().join("hokum/themes");
    let blocking_dir = themes_dir.join("runeshell.kdl");
    std::fs::create_dir_all(&blocking_dir).expect("create blocking directory at target path");

    let theme = crate::theme::ShellTheme::load_from_dir(
        &crate::theme::ThemeSource::OmarchyLive,
        dir.path(),
    );
    let client = HokumClient::from_paths(None, Some(dir.path().to_path_buf()));

    assert!(
        client.sync_theme(&theme).is_err(),
        "sync_theme must fail when target runeshell.kdl is a directory"
    );

    let entries: Vec<_> = std::fs::read_dir(&themes_dir)
        .expect("read themes dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        entries,
        vec!["runeshell.kdl".to_owned()],
        "no stray temp files may remain after failed atomic rename, found: {entries:?}"
    );
}

#[test]
fn render_theme_kdl_syncs_panel_border_modes_and_encodes_true_srgb_hex() {
    use startmenu_style::LiveHyprlandBorder;

    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    std::fs::create_dir_all(current.join("theme")).expect("mkdir theme");
    std::fs::write(current.join("theme.name"), "everforest\n").expect("write slug");
    std::fs::write(
        current.join("theme/colors.toml"),
        r##"
mode = "dark"
background = "#2d353b"
dark_background = "#21272c"
foreground = "#d3c6aa"
accent = "#a7c080"
color1 = "#e67e80"
"##,
    )
    .expect("write everforest colors");

    // 1. Linear-to-sRGB encoding preserves Everforest `#21272c` (opaque 0.98 -> `#21272cfa`),
    //    NOT darkened linear `#07090b`.
    let no_border_settings = LauncherSettings {
        panel_border: false,
        hyprland_border: true,
        transparency: TransparencySettings {
            enabled: false,
            ..TransparencySettings::default()
        },
        ..LauncherSettings::default()
    };
    let live = LiveHyprlandBorder {
        gradient: Some("ff3ee0e8 fff2751a 45deg".to_owned()),
        int_color: None,
        border_size: Some(3),
    };
    let no_border_theme = crate::theme::ShellTheme::load_from_dir_with_settings_and_hyprland(
        &ThemeSource::OmarchyLive,
        &current,
        &no_border_settings,
        Some(&live),
    );
    let no_border_kdl = render_theme_kdl(&no_border_theme);
    assert!(
        no_border_kdl.contains("fill \"#21272cfa\""),
        "expected true sRGB Everforest fill #21272cfa in:\n{no_border_kdl}"
    );
    assert!(
        !no_border_kdl.contains("fill \"#07090b"),
        "linear floats must not be written directly as sRGB hex:\n{no_border_kdl}"
    );
    assert_eq!(
        no_border_kdl.matches("border 0 \"#00000000\"").count(),
        2,
        "panel_border=false must emit `border 0 \"#00000000\"` in both tokens and critical rule:\n{no_border_kdl}"
    );

    // 2. panel_border=true && hyprland_border=false -> `border 1 "<srgb border_base>"`.
    let subtle_settings = LauncherSettings {
        panel_border: true,
        hyprland_border: false,
        ..LauncherSettings::default()
    };
    let subtle_theme = crate::theme::ShellTheme::load_from_dir_with_settings(
        &ThemeSource::OmarchyLive,
        &current,
        &subtle_settings,
    );
    let subtle_c = subtle_theme.look.kit.c.border_base;
    let expected_subtle_border = rgba_hex(subtle_c.r, subtle_c.g, subtle_c.b, subtle_c.a);
    let subtle_kdl = render_theme_kdl(&subtle_theme);
    assert!(
        subtle_kdl.contains(&format!("border 1 \"{expected_subtle_border}\"")),
        "expected subtle `border 1 \"{expected_subtle_border}\"` in:\n{subtle_kdl}"
    );
    assert!(
        subtle_kdl.contains("border 2 \"#"),
        "expected critical rule border 2 when panel_border=true:\n{subtle_kdl}"
    );

    // 3. panel_border=true && hyprland_border=true -> uses live Hyprland width & sRGB color.
    let hypr_settings = LauncherSettings {
        panel_border: true,
        hyprland_border: true,
        ..LauncherSettings::default()
    };
    let hypr_theme = crate::theme::ShellTheme::load_from_dir_with_settings_and_hyprland(
        &ThemeSource::OmarchyLive,
        &current,
        &hypr_settings,
        Some(&live),
    );
    let hypr_kdl = render_theme_kdl(&hypr_theme);
    assert!(
        hypr_kdl.contains("border 3 \"#3ee0e8\""),
        "expected Hyprland `border 3 \"#3ee0e8\"` in:\n{hypr_kdl}"
    );

    // Validate all three KDL outputs with `hokum check` when available on host.
    if let Some(hokum_bin) = find_hokum_binary() {
        let client = HokumClient::from_paths(None, Some(dir.path().to_path_buf()));
        let kdl_path = dir.path().join("hokum/themes/runeshell.kdl");
        for (label, theme) in [
            ("panel_border=false", &no_border_theme),
            ("panel_border=true,hyprland=false", &subtle_theme),
            ("panel_border=true,hyprland=true", &hypr_theme),
        ] {
            client.sync_theme(theme).expect("sync theme");
            let out = Command::new(&hokum_bin)
                .arg("check")
                .arg(&kdl_path)
                .env("XDG_CONFIG_HOME", dir.path())
                .stdin(Stdio::null())
                .output()
                .expect("run hokum check");
            assert!(
                out.status.success(),
                "hokum check rejected `{label}`:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
        }
    }
}

#[test]
fn atmosphere_presets_sync_all_four_hokum_shadow_tokens_and_border_overrides() {
    use startmenu_style::AtmosphereOverrides;

    let dir = tempfile::tempdir().expect("tempdir");
    let current = dir.path().join("current");
    let theme_dir = current.join("theme");
    std::fs::create_dir_all(&theme_dir).expect("mkdir");

    let presets_on = LauncherSettings::fresh_user_defaults();

    let cases = [
        (
            "mirai",
            "mode = \"dark\"\nbackground = \"#071114\"\ndark_background = \"#050c0f\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\n",
            "glow",
        ),
        (
            "gruvbox",
            "mode = \"dark\"\nbackground = \"#282828\"\ndark_background = \"#1e1e1e\"\nforeground = \"#d4be98\"\naccent = \"#7daea3\"\n",
            "deep",
        ),
        (
            "everforest",
            "mode = \"dark\"\nbackground = \"#2d353b\"\ndark_background = \"#21272c\"\nforeground = \"#d3c6aa\"\naccent = \"#7fbbb3\"\n",
            "soft",
        ),
        (
            "catppuccin-latte",
            "mode = \"light\"\nbackground = \"#eff1f5\"\nforeground = \"#4c4f69\"\naccent = \"#1e66f5\"\n",
            "soft",
        ),
        (
            "vantablack",
            "mode = \"dark\"\nbackground = \"#000000\"\nforeground = \"#ffffff\"\naccent = \"#8d8d8d\"\n",
            "flat",
        ),
    ];

    for (slug, colors_toml, expected_token) in cases {
        std::fs::write(current.join("theme.name"), format!("{slug}\n")).expect("write slug");
        std::fs::write(theme_dir.join("colors.toml"), colors_toml).expect("write colors");
        let theme = crate::theme::ShellTheme::load_from_dir_with_settings(
            &ThemeSource::OmarchyLive,
            &current,
            &presets_on,
        );
        let kdl = render_theme_kdl(&theme);
        assert!(
            kdl.contains(&format!("shadow \"{expected_token}\"")),
            "expected Hokum shadow `{expected_token}` for preset `{slug}`, got:\n{kdl}"
        );
    }

    // Overriding `panel_border = Some(false)` on Mirai emits `border 0 "#00000000"` while keeping `shadow "glow"`.
    std::fs::write(current.join("theme.name"), "mirai\n").expect("write mirai slug");
    std::fs::write(theme_dir.join("colors.toml"), cases[0].1).expect("write mirai colors");
    let no_border_override = LauncherSettings {
        theme_effect_presets: true,
        atmosphere_overrides: AtmosphereOverrides {
            panel_border: Some(false),
            ..AtmosphereOverrides::default()
        },
        ..LauncherSettings::default()
    };
    let mirai_override = crate::theme::ShellTheme::load_from_dir_with_settings(
        &ThemeSource::OmarchyLive,
        &current,
        &no_border_override,
    );
    let override_kdl = render_theme_kdl(&mirai_override);
    assert!(
        override_kdl.contains("shadow \"glow\""),
        "expected Mirai glow preserved with border override:\n{override_kdl}"
    );
    assert_eq!(
        override_kdl.matches("border 0 \"#00000000\"").count(),
        2,
        "panel_border=false override must emit border 0 in Hokum KDL:\n{override_kdl}"
    );
}
