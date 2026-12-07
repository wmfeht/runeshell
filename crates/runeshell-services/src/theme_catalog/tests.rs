use std::fs;
use std::os::unix::fs::symlink;
use std::sync::Arc;

use super::*;
use crate::thumbnails::omarchy_thumbnail_hash;

fn png_bytes(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out
}

fn setup_paths(root: &Path) -> ThemeCatalogPaths {
    let paths = ThemeCatalogPaths {
        system_themes_dir: root.join("system-themes"),
        user_themes_dir: root.join("user-themes"),
        user_backgrounds_dir: root.join("user-backgrounds"),
        current_dir: root.join("current"),
        thumbnail_cache_dir: root.join("cache"),
    };
    fs::create_dir_all(&paths.system_themes_dir).expect("mkdir system");
    fs::create_dir_all(&paths.user_themes_dir).expect("mkdir user");
    fs::create_dir_all(&paths.user_backgrounds_dir).expect("mkdir user bgs");
    fs::create_dir_all(paths.current_dir.join("theme/backgrounds")).expect("mkdir current");
    fs::create_dir_all(&paths.thumbnail_cache_dir).expect("mkdir cache");
    paths
}

#[test]
fn merges_system_and_user_themes_with_override_deletable_hardware_and_sort_rules() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = setup_paths(dir.path());

    // 1. Stock theme: tokyo-night (overridden by user dir -> not deletable, user colors win, stock preview fallback).
    let stock_tn = paths.system_themes_dir.join("tokyo-night");
    fs::create_dir_all(stock_tn.join("backgrounds")).expect("mkdir tn");
    fs::write(
        stock_tn.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#1a1b26\"\nforeground = \"#a9b1d6\"\naccent = \"#7aa2f7\"\n",
    )
    .expect("write stock tn colors");
    fs::write(stock_tn.join("preview.png"), png_bytes(1536, 864)).expect("write stock preview");
    fs::write(
        stock_tn.join("backgrounds/01-city.png"),
        png_bytes(1920, 1080),
    )
    .expect("write tn bg");

    let user_tn = paths.user_themes_dir.join("tokyo-night");
    fs::create_dir_all(&user_tn).expect("mkdir user tn");
    fs::write(
        user_tn.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#101118\"\nforeground = \"#d0d6f0\"\naccent = \"#ff77aa\"\n",
    )
    .expect("write user tn override colors");

    // 2. Stock theme with no preview.* -> falls back to lexicographically first background.
    let stock_ef = paths.system_themes_dir.join("everforest");
    fs::create_dir_all(stock_ef.join("backgrounds")).expect("mkdir ef");
    fs::write(
        stock_ef.join("colors.toml"),
        "background = \"#2d353b\"\nforeground = \"#d3c6aa\"\naccent = \"#a7c080\"\n",
    )
    .expect("write ef colors");
    fs::write(
        stock_ef.join("backgrounds/02-mist.png"),
        png_bytes(1920, 1080),
    )
    .expect("write bg 02");
    fs::write(
        stock_ef.join("backgrounds/01-forest.png"),
        png_bytes(2560, 1440),
    )
    .expect("write bg 01");

    // 3. Stock hardware-gated theme: skipped unless matcher approves.
    let stock_hw_skip = paths.system_themes_dir.join("anduril-bluechip");
    fs::create_dir_all(&stock_hw_skip).expect("mkdir hw skip");
    fs::write(stock_hw_skip.join("hardware"), "anduril,bluechip\n").expect("write hw");

    let stock_hw_ok = paths.system_themes_dir.join("special-book");
    fs::create_dir_all(&stock_hw_ok).expect("mkdir hw ok");
    fs::write(stock_hw_ok.join("hardware"), "acme,testbook-pro\n").expect("write hw ok");

    // 4. Pure user theme (real dir) -> deletable = true.
    let user_custom = paths.user_themes_dir.join("alpha-custom");
    fs::create_dir_all(&user_custom).expect("mkdir custom");
    fs::write(
        user_custom.join("colors.toml"),
        "background = \"#faf4ed\"\nforeground = \"#575279\"\naccent = \"#d7827e\"\n",
    )
    .expect("write light custom without mode");
    fs::write(
        user_custom.join("preview.webp"),
        b"RIFF\x00\x00\x00\x00WEBP",
    )
    .expect("write webp");

    // 5. Symlinked user theme -> deletable = false.
    let external_theme = dir.path().join("external-symlink-theme");
    fs::create_dir_all(&external_theme).expect("mkdir external");
    fs::write(
        external_theme.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#000000\"\n",
    )
    .expect("write ext colors");
    symlink(&external_theme, paths.user_themes_dir.join("linked-theme")).expect("symlink");

    // Mark tokyo-night active and seed a Tier-1 thumbnail cache hit for stock_tn/preview.png.
    fs::write(paths.current_dir.join("theme.name"), "tokyo-night\n").expect("write active");
    let tn_preview = stock_tn.join("preview.png");
    let tn_hash = omarchy_thumbnail_hash(&tn_preview).expect("hash");
    let tn_thumb = paths.thumbnail_cache_dir.join(format!("{tn_hash}.jpg"));
    fs::write(&tn_thumb, b"fake-thumb").expect("write cached thumb");

    // Seed Omarchy `index.tsv` entry for everforest under `~/.cache/omarchy/theme-selector/previews/everforest.png`
    // while the discovered preview is `system-themes/everforest/backgrounds/01-forest.png`.
    let ef_preview = stock_ef.join("backgrounds/01-forest.png");
    let ef_meta = fs::metadata(&ef_preview).expect("ef preview meta");
    #[cfg(unix)]
    let ef_mtime = {
        use std::os::unix::fs::MetadataExt;
        ef_meta.mtime()
    };
    #[cfg(not(unix))]
    let ef_mtime = 0i64;
    let ef_indexed_path = "/home/tester/.cache/omarchy/theme-selector/previews/everforest.png";
    let ef_hash = crate::thumbnails::md5_hex(
        format!("{ef_indexed_path}\t{}:{ef_mtime}", ef_meta.len()).as_bytes(),
    );
    let ef_thumb = paths.thumbnail_cache_dir.join(format!("{ef_hash}.jpg"));
    fs::write(&ef_thumb, b"fake-ef-thumb").expect("write cached ef thumb");
    fs::write(
        paths.thumbnail_cache_dir.join("index.tsv"),
        format!(
            "{ef_indexed_path}\t{}:{ef_mtime}\t{ef_hash}\n",
            ef_meta.len()
        ),
    )
    .expect("write index.tsv");

    let catalog = ThemeCatalogService::with_hardware_matcher(
        paths,
        Arc::new(|wanted| wanted.iter().any(|w| w == "acme,testbook-pro")),
    );

    let themes = catalog.list_themes();
    let slugs: Vec<&str> = themes.iter().map(|t| t.slug.as_str()).collect();
    assert_eq!(
        slugs,
        vec![
            "alpha-custom",
            "everforest",
            "linked-theme",
            "special-book",
            "tokyo-night",
        ]
    );

    // Check alpha-custom: pure user, deletable, luminance fallback detected light theme.
    let alpha = &themes[0];
    assert_eq!(alpha.name, "Alpha Custom");
    assert!(alpha.is_user && !alpha.is_stock);
    assert!(alpha.deletable);
    assert!(alpha.is_light);
    assert_eq!(alpha.preview_path, Some(user_custom.join("preview.webp")));

    // Check everforest: stock only, not deletable, lexicographically first background preview,
    // matched via Omarchy `index.tsv` symlinked preview entry.
    let ef = &themes[1];
    assert_eq!(ef.name, "Everforest");
    assert!(!ef.is_user && ef.is_stock);
    assert!(!ef.deletable);
    assert!(!ef.is_light);
    assert_eq!(
        ef.preview_path,
        Some(stock_ef.join("backgrounds/01-forest.png"))
    );
    assert_eq!(ef.preview_file_size, Some(ef_meta.len()));
    assert_eq!(ef.thumbnail_path, Some(ef_thumb));
    assert_eq!(ef.background_count, 2);

    // Check linked-theme: symlinked user theme is NOT deletable, has no preview.
    let linked = &themes[2];
    assert!(linked.is_user && !linked.is_stock);
    assert!(!linked.deletable);
    assert_eq!(linked.preview_path, None);
    assert_eq!(linked.preview_file_size, None);

    // Check tokyo-night: user override shadows stock -> not deletable, active, user accent wins,
    // falls back to stock preview & attaches cached thumbnail and preview_file_size.
    let tn = &themes[4];
    assert_eq!(tn.name, "Tokyo Night");
    assert!(tn.is_user && tn.is_stock);
    assert!(!tn.deletable);
    assert!(tn.is_active);
    assert_eq!(tn.palette.accent, "#ff77aa");
    assert_eq!(tn.palette.background, "#101118");
    assert_eq!(tn.preview_path, Some(tn_preview.clone()));
    assert_eq!(
        tn.preview_file_size,
        Some(fs::metadata(&tn_preview).expect("preview meta").len())
    );
    assert_eq!(tn.thumbnail_path, Some(tn_thumb));
}

#[test]
fn lists_backgrounds_for_current_specific_and_all_themes_with_dimensions_and_active_flag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = setup_paths(dir.path());

    // Active theme: tokyo-night with staged current/theme/backgrounds + user backgrounds dir.
    fs::write(paths.current_dir.join("theme.name"), "tokyo-night\n").expect("write active");
    let cur_bg1 = paths.current_dir.join("theme/backgrounds/01-neon-city.png");
    let cur_vid = paths.current_dir.join("theme/backgrounds/02-rain_loop.mp4");
    let cur_ignored = paths.current_dir.join("theme/backgrounds/notes.txt");
    fs::write(&cur_bg1, png_bytes(3840, 2160)).expect("write cur_bg1");
    fs::write(&cur_vid, b"mp4-placeholder").expect("write cur_vid");
    fs::write(&cur_ignored, b"ignore me").expect("write txt");

    let user_tn_bgs = paths.user_backgrounds_dir.join("tokyo-night");
    fs::create_dir_all(&user_tn_bgs).expect("mkdir user tn bgs");
    let user_bg = user_tn_bgs.join("03_user-sky.png");
    fs::write(&user_bg, png_bytes(2560, 1440)).expect("write user bg");

    // Second theme: everforest (not active).
    let stock_ef = paths.system_themes_dir.join("everforest");
    fs::create_dir_all(stock_ef.join("backgrounds")).expect("mkdir ef bgs");
    let ef_bg = stock_ef.join("backgrounds/01-pine-ridge.png");
    fs::write(&ef_bg, png_bytes(1920, 1080)).expect("write ef bg");

    // Also create system dir for tokyo-night so `all_themes` discovers both.
    let stock_tn = paths.system_themes_dir.join("tokyo-night");
    fs::create_dir_all(&stock_tn).expect("mkdir stock tn");

    // Point current/background symlink to user_bg.
    symlink(&user_bg, paths.current_dir.join("background")).expect("symlink bg");

    let catalog = ThemeCatalogService::new(paths);

    // 1. Default (active theme): should include current/theme/backgrounds + user_backgrounds/tokyo-night.
    let current_bgs = catalog.list_backgrounds(None, false);
    assert_eq!(current_bgs.len(), 3);

    assert_eq!(current_bgs[0].filename, "01-neon-city.png");
    assert_eq!(current_bgs[0].label, "Neon City");
    assert_eq!(current_bgs[0].theme_slug, "tokyo-night");
    assert!(!current_bgs[0].is_user);
    assert!(!current_bgs[0].is_video);
    assert!(!current_bgs[0].is_active);
    assert_eq!(current_bgs[0].width, Some(3840));
    assert_eq!(current_bgs[0].height, Some(2160));

    assert_eq!(current_bgs[1].filename, "02-rain_loop.mp4");
    assert_eq!(current_bgs[1].label, "Rain Loop");
    assert!(current_bgs[1].is_video);
    assert_eq!(current_bgs[1].width, None);
    assert_eq!(current_bgs[1].height, None);

    assert_eq!(current_bgs[2].filename, "03_user-sky.png");
    assert_eq!(current_bgs[2].label, "User Sky");
    assert!(current_bgs[2].is_user);
    assert!(current_bgs[2].is_active);
    assert_eq!(current_bgs[2].width, Some(2560));
    assert_eq!(current_bgs[2].height, Some(1440));

    // 2. Specific non-active theme.
    let ef_bgs = catalog.list_backgrounds(Some("everforest"), false);
    assert_eq!(ef_bgs.len(), 1);
    assert_eq!(ef_bgs[0].label, "Pine Ridge");
    assert_eq!(ef_bgs[0].width, Some(1920));
    assert_eq!(ef_bgs[0].height, Some(1080));

    // 3. All themes scope combines both themes cleanly.
    let all_bgs = catalog.list_backgrounds(None, true);
    assert_eq!(all_bgs.len(), 4);
    assert!(all_bgs.iter().any(|b| b.theme_slug == "everforest"));
    assert!(
        all_bgs
            .iter()
            .any(|b| b.theme_slug == "tokyo-night" && b.is_active)
    );

    // 4. CurrentThemeInfo reflects active slug, display name, and resolved background path.
    let info = catalog.current_info();
    assert_eq!(info.slug.as_deref(), Some("tokyo-night"));
    assert_eq!(info.name.as_deref(), Some("Tokyo Night"));
    assert_eq!(info.background, fs::canonicalize(&user_bg).ok());
}

#[test]
fn parses_colors_toml_with_quattro_ansi_and_default_fallbacks() {
    let full = r##"
mode = "light"
background = "#eff1f5"
dark_background = "#e3e4e8"
darker_background = "#d7d8dc"
lighter_background = "#dce0e8"
foreground = "#4c4f69"
accent = "#1e66f5"
selection = "#ccd0da"
muted = "#acb0be"
red = "#d20f39"
orange = "#d84e2b"
yellow = "#df8e1d"
green = "#40a02b"
cyan = "#179299"
blue = "#1e66f5"
magenta = "#ea76cb"
"##;
    let (palette, is_light) = parse_colors_toml(full);
    assert!(is_light);
    assert_eq!(palette.background, "#eff1f5");
    assert_eq!(palette.dark_background, "#e3e4e8");
    assert_eq!(palette.darker_background, "#d7d8dc");
    assert_eq!(palette.lighter_background, "#dce0e8");
    assert_eq!(palette.orange, "#d84e2b");
    assert_eq!(palette.magenta, "#ea76cb");

    // Legacy ANSI color1..color6 fallback + missing mode luminance dark detection.
    let legacy = r##"
background = "#11121a"
foreground = "#eeeeee"
accent = "#33ccff"
color1 = "#ff1122"
color2 = "#22ff33"
color3 = "#ffee22"
color4 = "#2255ff"
color5 = "#cc44ff"
color6 = "#22eeff"
"##;
    let (legacy_pal, legacy_light) = parse_colors_toml(legacy);
    assert!(!legacy_light);
    assert_eq!(legacy_pal.dark_background, "#11121a");
    assert_eq!(legacy_pal.red, "#ff1122");
    assert_eq!(legacy_pal.green, "#22ff33");
    assert_eq!(legacy_pal.yellow, "#ffee22");
    assert_eq!(legacy_pal.blue, "#2255ff");
    assert_eq!(legacy_pal.magenta, "#cc44ff");
    assert_eq!(legacy_pal.cyan, "#22eeff");

    // Malformed TOML degrades cleanly to defaults.
    let (fallback, fb_light) = parse_colors_toml("not valid = [toml");
    assert!(!fb_light);
    assert_eq!(fallback, ThemePalette::default());
}

#[test]
fn validates_slugs_labels_and_rejects_unsafe_mutations_before_spawning() {
    assert!(validate_theme_slug("tokyo-night").is_ok());
    assert!(validate_theme_slug("").is_err());
    assert!(validate_theme_slug("   ").is_err());
    assert!(validate_theme_slug(".hidden").is_err());
    assert!(validate_theme_slug("-flag").is_err());
    assert!(validate_theme_slug("--help").is_err());
    assert!(validate_theme_slug("../escape").is_err());
    assert!(validate_theme_slug("a/b").is_err());
    assert!(validate_theme_slug("a\\b").is_err());
    assert!(validate_theme_slug("bad\0slug").is_err());
    assert!(validate_theme_slug("bad\nslug").is_err());
    assert!(validate_theme_slug("bad\x1bslug").is_err());

    assert_eq!(theme_display_name("tokyo-night"), "Tokyo Night");
    assert_eq!(theme_display_name("catppuccin-latte"), "Catppuccin Latte");
    assert_eq!(
        clean_background_label("01-tokyo-night_sky.png"),
        "Tokyo Night Sky"
    );
    assert_eq!(
        clean_background_label("004 - misty_peaks.jpg"),
        "Misty Peaks"
    );
    assert_eq!(clean_background_label("123.png"), "123");

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = setup_paths(dir.path());
    fs::create_dir_all(paths.system_themes_dir.join("stock-only")).expect("mkdir stock");
    // Leading-`-` and hidden directories must be skipped by `list_themes()`.
    fs::create_dir_all(paths.system_themes_dir.join("-flag-stock")).expect("mkdir -flag-stock");
    fs::create_dir_all(paths.user_themes_dir.join("-flag-user")).expect("mkdir -flag-user");
    // Malformed `current/theme.name` must not pollute `list_backgrounds(None, true)`.
    fs::write(paths.current_dir.join("theme.name"), "-injected\n").expect("write bad active");
    fs::write(
        paths.current_dir.join("theme/backgrounds/01-bg.png"),
        png_bytes(640, 480),
    )
    .expect("write bg");

    let catalog = ThemeCatalogService::new(paths.clone());
    let listed_slugs: Vec<String> = catalog.list_themes().into_iter().map(|t| t.slug).collect();
    assert_eq!(listed_slugs, vec!["stock-only".to_owned()]);
    assert!(catalog.list_backgrounds(None, false).is_empty());
    assert!(catalog.list_backgrounds(None, true).is_empty());

    // Relative leading-`-` background paths canonicalize to an absolute path starting with `/`,
    // and directories/nonexistent leading-`-` paths are rejected.
    let dash_bg = dir.path().join("-dash-wallpaper.png");
    fs::write(&dash_bg, png_bytes(1920, 1080)).expect("write -dash-wallpaper");
    let resolved = resolve_background_path(&dash_bg).expect("canonicalize -dash-wallpaper");
    assert!(resolved.is_absolute());
    assert!(!resolved.to_string_lossy().starts_with('-'));
    assert!(resolve_background_path(Path::new("-nonexistent.png")).is_err());
    assert!(resolve_background_path(dir.path()).is_err());

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio rt");
    rt.block_on(async {
        assert!(catalog.apply_theme("../evil").await.is_err());
        assert!(catalog.apply_theme("--help").await.is_err());
        assert!(catalog.apply_theme("bad\nname").await.is_err());
        assert!(
            catalog
                .set_background(Path::new("-nonexistent.png"))
                .await
                .is_err()
        );
        assert!(
            catalog
                .set_background(Path::new("/nonexistent/file.png"))
                .await
                .is_err()
        );
        assert!(catalog.remove_theme("stock-only").await.is_err());
        assert!(catalog.remove_theme("-flag-user").await.is_err());
        assert!(catalog.remove_theme("does-not-exist").await.is_err());
    });
}
