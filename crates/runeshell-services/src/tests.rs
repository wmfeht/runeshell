use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde_json::{Map, json};

use super::*;
use crate::config::write_file_atomic;

#[test]
fn tracks_slice_revisions_and_dirty_domains() {
    let base = SliceRevisions::initial();
    assert_eq!(base.hyprland, 1);
    assert_eq!(base.theme, 1);
    assert_eq!(base.clock, 1);
    assert_eq!(base.notifications, 1);
    assert_eq!(base.launcher, 1);
    assert_eq!(base.config, 1);
    assert_eq!(base.geometry, 1);
    assert!(base.changed_slices(&base).is_empty());
    assert!(!base.any_changed(&base, &ServiceSlice::ALL));

    let mut next = base;
    next.bump(ServiceSlice::Config);
    next.bump(ServiceSlice::Geometry);

    assert_eq!(next.get(ServiceSlice::Config), 2);
    assert_eq!(next.get(ServiceSlice::Geometry), 2);
    assert_eq!(next.get(ServiceSlice::Clock), 1);
    assert_eq!(
        next.changed_slices(&base),
        vec![ServiceSlice::Config, ServiceSlice::Geometry]
    );
    assert!(next.any_changed(&base, &[ServiceSlice::Config]));
    assert!(!next.any_changed(&base, &[ServiceSlice::Clock, ServiceSlice::Theme]));
}

#[test]
fn service_hub_selective_subscribers_and_async_runtime_helpers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("omarchy/shell.json");
    let shell_toml = dir.path().join("omarchy/shell.toml");
    let theme_dir = dir.path().join("current");

    write_file_atomic(
        &shell_json,
        br#"{
          "keepTop": 42,
          "bar": {
            "position": "top",
            "background": "opaque",
            "layout": {
              "center": [{ "id": "omarchy.clock", "format": "HH:mm" }]
            }
          }
        }"#,
    )
    .expect("seed shell.json");
    write_file_atomic(&shell_toml, b"[font]\nbase-size = 14\n").expect("seed shell.toml");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::OmarchyLive,
        true,
        shell_json.clone(),
        shell_toml,
        theme_dir,
    );

    // Offline constructor never probes live Hyprland or launcher.
    assert!(hub.hyprland_client().is_none());
    let snap0 = hub.snapshot();
    assert!(!snap0.hyprland.connected);
    assert!(!snap0.launcher.available);
    assert!(!snap0.notifications.dbus_owned);

    // Async runtime handle + spawn_task + spawn_blocking work cleanly.
    let task_result = hub.runtime_handle().block_on(async {
        let a = hub.spawn_task(async { 21usize }).await.expect("spawn_task");
        let b = hub
            .spawn_blocking(|| 21usize)
            .await
            .expect("spawn_blocking");
        a + b
    });
    assert_eq!(task_result, 42);

    let initial = hub.snapshot();
    assert!((initial.style.font.base_size - 14.0).abs() < 1e-6);
    assert_eq!(initial.slices, SliceRevisions::initial());

    let all_hits = Arc::new(AtomicUsize::new(0));
    let config_hits = Arc::new(AtomicUsize::new(0));
    let hypr_hits = Arc::new(AtomicUsize::new(0));

    {
        let c = Arc::clone(&all_hits);
        hub.subscribe(move |_| {
            c.fetch_add(1, Ordering::AcqRel);
        });
    }
    {
        let c = Arc::clone(&config_hits);
        hub.subscribe_slices(&[ServiceSlice::Config], move |_| {
            c.fetch_add(1, Ordering::AcqRel);
        });
    }
    {
        let c = Arc::clone(&hypr_hits);
        hub.subscribe_slices(&[ServiceSlice::Hyprland], move |_| {
            c.fetch_add(1, Ordering::AcqRel);
        });
    }

    // Preview workspace switch bumps only Hyprland slice.
    hub.switch_workspace(2).expect("switch preview workspace");
    assert_eq!(all_hits.load(Ordering::Acquire), 1);
    assert_eq!(hypr_hits.load(Ordering::Acquire), 1);
    assert_eq!(config_hits.load(Ordering::Acquire), 0);
    assert_eq!(hub.snapshot().slices.hyprland, 2);
    assert_eq!(hub.snapshot().slices.config, 1);

    // Inline widget config patch persists atomically and bumps only Config slice.
    let mut patch = Map::new();
    patch.insert("format".to_owned(), json!("dddd HH:mm"));
    let updated = hub
        .update_widget_config("omarchy.clock", &patch)
        .expect("update_widget_config");
    assert!(updated);
    assert_eq!(all_hits.load(Ordering::Acquire), 2);
    assert_eq!(hypr_hits.load(Ordering::Acquire), 1);
    assert_eq!(config_hits.load(Ordering::Acquire), 1);
    assert_eq!(hub.snapshot().slices.config, 2);

    let on_disk = ShellConfig::load_from_path(&shell_json).expect("reload disk json");
    assert_eq!(on_disk.extra.get("keepTop"), Some(&json!(42)));
    let (_, clock) = on_disk
        .bar
        .layout
        .find_entry("omarchy.clock")
        .expect("clock");
    assert_eq!(clock.get("format"), Some(&json!("dddd HH:mm")));
}

#[test]
fn service_hub_inotify_reloads_theme_and_config_live() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("cfg/shell.json");
    let shell_toml = dir.path().join("cfg/shell.toml");
    let theme_dir = dir.path().join("current");
    fs::create_dir_all(theme_dir.join("theme")).expect("mkdir theme");
    write_file_atomic(&shell_json, br#"{"bar":{"position":"top"}}"#).expect("seed json");
    write_file_atomic(&shell_toml, b"[font]\nbase-size = 12\n").expect("seed toml");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::OmarchyLive,
        true,
        shell_json.clone(),
        shell_toml,
        theme_dir.clone(),
    );

    let (cfg_tx, cfg_rx) = mpsc::channel();
    hub.subscribe_slices(&[ServiceSlice::Config], move |snap| {
        let _ = cfg_tx.send(snap.config.bar.position);
    });

    let (theme_tx, theme_rx) = mpsc::channel();
    hub.subscribe_slices(&[ServiceSlice::Theme], move |snap| {
        let _ = theme_tx.send(snap.theme.id.clone());
    });

    hub.start();

    // Atomic save to shell.json triggers Config reload via inotify.
    write_file_atomic(&shell_json, br#"{"bar":{"position":"bottom"}}"#).expect("update json");
    let new_pos = cfg_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("inotify config reload");
    assert_eq!(new_pos, BarPosition::Bottom);

    // Writing Omarchy theme files triggers Theme reload via inotify.
    fs::write(theme_dir.join("theme.name"), "mirai\n").expect("write theme.name");
    fs::write(
        theme_dir.join("theme/colors.toml"),
        "mode = \"dark\"\nbackground = \"#071114\"\ndark_background = \"#050c0f\"\nforeground = \"#cde3e0\"\naccent = \"#3ee0e8\"\n",
    )
    .expect("write colors.toml");
    let new_theme_id = theme_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("inotify theme reload");
    assert_eq!(new_theme_id, "mirai");

    // Transient mid-write state (`theme.name` updated while `colors.toml` temporarily removed)
    // must NOT flash the fallback theme.
    fs::remove_file(theme_dir.join("theme/colors.toml")).expect("remove colors temporarily");
    fs::write(theme_dir.join("theme.name"), "nordic\n").expect("write next slug");
    assert!(
        theme_rx.recv_timeout(Duration::from_millis(180)).is_err(),
        "transient None from read_from must not trigger fallback reload"
    );
    assert_eq!(hub.snapshot().theme.id, "mirai");

    // Once `colors.toml` arrives, the new theme loads cleanly.
    fs::write(
        theme_dir.join("theme/colors.toml"),
        "mode = \"dark\"\nbackground = \"#10151c\"\ndark_background = \"#0c1016\"\nforeground = \"#d8dee9\"\naccent = \"#88c0d0\"\n",
    )
    .expect("write nordic colors");
    let next_theme_id = theme_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("reload after colors.toml appears");
    assert_eq!(next_theme_id, "nordic");

    // Dropping the hub without explicit `stop()` shuts down background workers cleanly.
    let running_flag = Arc::clone(&hub.inner.running);
    assert!(running_flag.load(Ordering::Acquire));
    drop(hub);
    assert!(
        !running_flag.load(Ordering::Acquire),
        "OwnedRuntime::drop should clear running flag"
    );
}

#[test]
fn concurrent_update_widget_config_calls_do_not_clobber_each_other() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("cfg/shell.json");
    let shell_toml = dir.path().join("cfg/shell.toml");
    let theme_dir = dir.path().join("current");

    write_file_atomic(
        &shell_json,
        br#"{
          "bar": {
            "layout": {
              "center": [{ "id": "omarchy.clock" }]
            }
          }
        }"#,
    )
    .expect("seed json");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::OmarchyLive,
        true,
        shell_json.clone(),
        shell_toml,
        theme_dir,
    );

    let threads: Vec<_> = (0..8)
        .map(|idx| {
            let hub = hub.clone();
            std::thread::spawn(move || {
                let mut patch = Map::new();
                patch.insert(format!("key_{idx}"), json!(idx));
                assert!(
                    hub.update_widget_config("omarchy.clock", &patch)
                        .expect("update_widget_config")
                );
            })
        })
        .collect();

    for handle in threads {
        handle.join().expect("writer thread");
    }

    let on_disk = ShellConfig::load_from_path(&shell_json).expect("reload disk json");
    let (_, clock) = on_disk
        .bar
        .layout
        .find_entry("omarchy.clock")
        .expect("clock entry");
    for idx in 0..8 {
        assert_eq!(clock.get(&format!("key_{idx}")), Some(&json!(idx)));
    }
}

#[test]
fn service_hub_offline_mode_skips_live_dbus_and_dispatches_all_domains() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("cfg/shell.json");
    let shell_toml = dir.path().join("cfg/shell.toml");
    let theme_dir = dir.path().join("current");
    write_file_atomic(&shell_json, br#"{"bar":{"position":"top"}}"#).expect("seed json");
    write_file_atomic(&shell_toml, b"[font]\nbase-size = 12\n").expect("seed toml");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::OmarchyLive,
        true,
        shell_json,
        shell_toml,
        theme_dir,
    );
    assert!(hub.is_offline());

    // Starting an offline hub must stay 100% offline (never connects to host D-Bus or PipeWire).
    hub.start();
    let snap = hub.snapshot();
    assert!(!snap.tray.available);
    assert!(!snap.media.available);
    assert!(!snap.network.available);
    assert!(!snap.power.available);
    assert!(!snap.pipewire.available);
    assert!(!snap.idle.is_inhibited());
    assert!(!snap.fcitx5.available);

    // All 14 slices start at revision 1.
    for slice in ServiceSlice::ALL {
        assert_eq!(snap.slices.get(slice), 1);
    }

    // Seed mock tray & media state and verify query_domain dispatch.
    hub.tray().set_snapshot(TraySnapshot {
        available: true,
        watcher_hosted: true,
        items: vec![TrayItem {
            service_key: ":1.5/StatusNotifierItem".to_owned(),
            bus_name: ":1.5".to_owned(),
            object_path: "/StatusNotifierItem".to_owned(),
            id: "hokum".to_owned(),
            title: "Hokum".to_owned(),
            status: TrayStatus::Active,
            icon_name: Some("hokum-symbolic".to_owned()),
            icon_theme_path: None,
            icon_path: None,
            is_symbolic: true,
            pixmap: None,
            tooltip_title: None,
            tooltip_description: None,
            item_is_menu: false,
            menu_path: None,
        }],
    });
    let tray_items = hub
        .query_domain("tray", "items", serde_json::Value::Null)
        .expect("tray.items");
    assert_eq!(tray_items.as_array().map(Vec::len), Some(1));

    hub.media().set_players(
        vec![
            MprisPlayer {
                bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
                key: "spotify".to_owned(),
                identity: "Spotify".to_owned(),
                playback_status: PlaybackStatus::Playing,
                title: "Lunares".to_owned(),
                artist: "Atmolifter".to_owned(),
                album: String::new(),
                art_url: None,
                can_play: true,
                can_pause: true,
                can_go_next: true,
                can_go_previous: true,
                can_control: true,
                is_proxy: false,
                has_active_audio_stream: false,
            },
            MprisPlayer {
                bus_name: "org.mpris.MediaPlayer2.mpv".to_owned(),
                key: "mpv".to_owned(),
                identity: "mpv".to_owned(),
                playback_status: PlaybackStatus::Paused,
                title: "Ambient".to_owned(),
                artist: "Drone".to_owned(),
                album: String::new(),
                art_url: None,
                can_play: true,
                can_pause: true,
                can_go_next: true,
                can_go_previous: true,
                can_control: true,
                is_proxy: false,
                has_active_audio_stream: false,
            },
        ],
        true,
    );
    let active = hub
        .query_domain("mpris", "active", serde_json::Value::Null)
        .expect("mpris.active");
    assert_eq!(active.get("key"), Some(&json!("spotify")));
    let next_src = hub
        .query_domain("mpris", "source_next", serde_json::Value::Null)
        .expect("mpris.source_next");
    assert_eq!(next_src.get("key"), Some(&json!("mpv")));
    assert_eq!(hub.snapshot().slices.media, 2);

    // Idle toggle writes isolated temp stay-awake flag and bumps Idle slice.
    let idle_on = hub
        .query_domain("idle", "toggle", serde_json::Value::Null)
        .expect("idle.toggle");
    assert_eq!(idle_on.get("stay_awake"), Some(&json!(true)));
    assert_eq!(
        hub.query_domain("idle", "is_inhibited", serde_json::Value::Null)
            .expect("idle.is_inhibited"),
        json!(true)
    );
    assert_eq!(hub.snapshot().slices.idle, 2);

    // Power, Network, PipeWire, Fcitx5, Hyprland, Notifications read queries succeed cleanly offline.
    assert!(
        hub.query_domain("network", "status", serde_json::Value::Null)
            .is_ok()
    );
    assert!(
        hub.query_domain("upower", "state", serde_json::Value::Null)
            .is_ok()
    );
    assert!(
        hub.query_domain("power_profiles", "list", serde_json::Value::Null)
            .is_ok()
    );
    assert!(
        hub.query_domain("pipewire", "nodes", serde_json::Value::Null)
            .is_ok()
    );
    assert!(
        hub.query_domain("pipewire", "peak_level", serde_json::Value::Null)
            .is_ok()
    );
    assert!(
        hub.query_domain("fcitx5", "state", serde_json::Value::Null)
            .is_ok()
    );
    assert!(
        hub.query_domain("hyprland", "workspaces", serde_json::Value::Null)
            .is_ok()
    );
    assert!(
        hub.query_domain("notifications", "is_dnd", serde_json::Value::Null)
            .is_ok()
    );
    assert!(
        hub.query_domain("hokum", "is_dnd", serde_json::Value::Null)
            .is_err()
    );
    assert!(
        hub.query_domain("unknown_domain", "state", serde_json::Value::Null)
            .is_err()
    );

    hub.stop();
}

#[test]
fn service_hub_theme_preview_applies_and_reverts_without_mutating_disk_and_watches_catalog() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("cfg/shell.json");
    let shell_toml = dir.path().join("cfg/shell.toml");
    let catalog_paths = ThemeCatalogPaths {
        system_themes_dir: dir.path().join("system-themes"),
        user_themes_dir: dir.path().join("user-themes"),
        user_backgrounds_dir: dir.path().join("user-backgrounds"),
        current_dir: dir.path().join("current"),
        thumbnail_cache_dir: dir.path().join("thumb-cache"),
    };
    fs::create_dir_all(catalog_paths.system_themes_dir.join("mirai")).expect("mkdir mirai");
    fs::create_dir_all(catalog_paths.system_themes_dir.join("everforest"))
        .expect("mkdir everforest");
    fs::create_dir_all(&catalog_paths.user_themes_dir).expect("mkdir user themes");
    fs::create_dir_all(&catalog_paths.user_backgrounds_dir).expect("mkdir user bgs");
    fs::create_dir_all(catalog_paths.current_dir.join("theme")).expect("mkdir current");

    let mirai_colors = r##"
mode = "dark"
background = "#071114"
dark_background = "#050c0f"
foreground = "#cde3e0"
accent = "#3ee0e8"
hyprland_active_border = "#3ee0e8 #f2751a 45deg"
"##;
    let everforest_colors = r##"
mode = "dark"
background = "#2d353b"
dark_background = "#21272c"
foreground = "#d3c6aa"
accent = "#a7c080"
hyprland_active_border = "#a7c080 #83c092 90deg"
"##;

    fs::write(
        catalog_paths.system_themes_dir.join("mirai/colors.toml"),
        mirai_colors,
    )
    .expect("write mirai");
    fs::write(
        catalog_paths
            .system_themes_dir
            .join("everforest/colors.toml"),
        everforest_colors,
    )
    .expect("write everforest");
    fs::write(catalog_paths.current_dir.join("theme.name"), "mirai\n").expect("write active");
    fs::write(
        catalog_paths.current_dir.join("theme/colors.toml"),
        mirai_colors,
    )
    .expect("write current colors");

    let hub = ServiceHub::with_explicit_paths_and_catalog(
        ThemeSource::OmarchyLive,
        true,
        shell_json,
        shell_toml,
        None,
        catalog_paths.clone(),
    );

    assert_eq!(hub.snapshot().theme.id, "mirai");
    assert_eq!(hub.preview_theme_slug(), None);

    let (theme_tx, theme_rx) = mpsc::channel();
    hub.subscribe_slices(&[ServiceSlice::Theme], move |snap| {
        let _ = theme_tx.send(snap.theme.id.clone());
    });

    // Apply transient in-memory preview for `everforest`.
    hub.set_theme_preview(Some("everforest"))
        .expect("set_theme_preview");
    assert_eq!(hub.preview_theme_slug().as_deref(), Some("everforest"));
    assert_eq!(hub.snapshot().theme.id, "everforest");
    assert_eq!(
        theme_rx
            .recv_timeout(Duration::from_secs(1))
            .ok()
            .as_deref(),
        Some("everforest")
    );
    let preview_border = hub
        .snapshot()
        .theme
        .hyprland_border
        .expect("preview border");
    assert!(preview_border.is_gradient());
    assert!((preview_border.angle_deg - 90.0).abs() < 0.001);

    // Disk state MUST remain untouched during preview.
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(
        fs::read_to_string(catalog_paths.current_dir.join("theme.name"))
            .expect("read disk theme.name")
            .trim(),
        "mirai"
    );

    // Active snapshot still displays the transient preview until cleared.
    assert_eq!(hub.preview_theme_slug().as_deref(), Some("everforest"));
    assert_eq!(hub.snapshot().theme.id, "everforest");

    // Query domain `theme.list` and `theme.current` work cleanly.
    let listed = hub
        .query_domain("theme", "list", serde_json::Value::Null)
        .expect("theme.list");
    assert_eq!(listed.as_array().map(Vec::len), Some(2));
    let current = hub
        .query_domain("theme", "current", serde_json::Value::Null)
        .expect("theme.current");
    assert_eq!(current.get("slug"), Some(&json!("mirai")));

    // Invalid preview slug fails cleanly without disturbing active preview.
    assert!(hub.set_theme_preview(Some("../nope")).is_err());
    assert!(hub.set_theme_preview(Some("nonexistent")).is_err());

    // Clearing preview (`None`) immediately restores `mirai` and publishes snapshot update.
    hub.set_theme_preview(None).expect("clear preview");
    assert_eq!(hub.preview_theme_slug(), None);
    assert_eq!(hub.snapshot().theme.id, "mirai");
    assert_eq!(
        theme_rx
            .recv_timeout(Duration::from_secs(1))
            .ok()
            .as_deref(),
        Some("mirai")
    );

    // Watched theme catalog directory changes invalidate catalog and emit a refresh.
    let rev_before = hub.theme_catalog().catalog_revision();
    let (cat_tx, cat_rx) = mpsc::channel();
    hub.theme_catalog().subscribe_changes(move |rev| {
        let _ = cat_tx.send(rev);
    });
    hub.start();

    let new_user_theme = catalog_paths.user_themes_dir.join("solar-dusk");
    fs::create_dir_all(&new_user_theme).expect("mkdir solar-dusk");
    fs::write(
        new_user_theme.join("colors.toml"),
        "mode = \"dark\"\nbackground = \"#12121a\"\nforeground = \"#e0e0e0\"\naccent = \"#ffaa33\"\n",
    )
    .expect("write solar-dusk colors");

    let rev_after = cat_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("catalog watcher fired");
    assert!(rev_after > rev_before);
    assert!(
        hub.theme_catalog()
            .list_themes()
            .iter()
            .any(|t| t.slug == "solar-dusk" && t.deletable)
    );

    // A live theme reload while a preview is active must clear `preview_theme_slug` and apply the
    // real active theme cleanly.
    hub.set_theme_preview(Some("everforest"))
        .expect("re-enter preview");
    assert_eq!(hub.preview_theme_slug().as_deref(), Some("everforest"));
    assert_eq!(hub.snapshot().theme.id, "everforest");

    // Drain any prior Theme events before writing the new active theme on disk.
    while theme_rx.try_recv().is_ok() {}
    fs::write(catalog_paths.current_dir.join("theme.name"), "solar-dusk\n")
        .expect("write live solar-dusk slug");
    fs::write(
        catalog_paths.current_dir.join("theme/colors.toml"),
        "mode = \"dark\"\nbackground = \"#12121a\"\nforeground = \"#e0e0e0\"\naccent = \"#ffaa33\"\n",
    )
    .expect("write live solar-dusk colors");

    let live_deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut saw_solar_dusk = false;
    while std::time::Instant::now() < live_deadline {
        if let Ok(id) = theme_rx.recv_timeout(Duration::from_millis(100))
            && id == "solar-dusk"
        {
            saw_solar_dusk = true;
            break;
        }
    }
    assert!(
        saw_solar_dusk,
        "live theme reload must supersede active preview and publish `solar-dusk`"
    );
    assert_eq!(hub.preview_theme_slug(), None);
    assert_eq!(hub.snapshot().theme.id, "solar-dusk");

    hub.stop();
}

#[test]
fn offline_service_hub_wires_wave1_domains_and_slices() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_json = dir.path().join("shell.json");
    let shell_toml = dir.path().join("shell.toml");
    let theme_dir = dir.path().join("current");
    fs::write(
        &shell_json,
        r#"{
          "idle": { "screensaver": 120, "lock": 240 }
        }"#,
    )
    .expect("write shell.json");
    fs::write(&shell_toml, "").expect("write shell.toml");
    fs::create_dir_all(&theme_dir).expect("mkdir theme");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        false,
        shell_json,
        shell_toml,
        theme_dir,
    );

    // `shell.json` idle config propagates into `IdleMonitor` offline cleanly.
    let mon = hub
        .query_domain("idle", "monitor_status", serde_json::Value::Null)
        .expect("idle.monitor_status");
    assert_eq!(mon.get("screensaver"), Some(&json!(120)));
    assert_eq!(mon.get("lock"), Some(&json!(240)));
    assert_eq!(mon.get("enabled"), Some(&json!(true)));

    let disabled = hub
        .query_domain("idle", "set_enabled", json!(false))
        .expect("idle.set_enabled");
    assert_eq!(disabled.get("enabled"), Some(&json!(false)));
    let toggled = hub
        .query_domain("idle", "toggle_enabled", serde_json::Value::Null)
        .expect("idle.toggle_enabled");
    assert_eq!(toggled.get("enabled"), Some(&json!(true)));
    let reconfigured = hub
        .query_domain(
            "idle",
            "set_config",
            json!({ "screensaver": 90, "lock": 180 }),
        )
        .expect("idle.set_config");
    assert_eq!(reconfigured.get("screensaver"), Some(&json!(90)));
    assert_eq!(reconfigured.get("lock"), Some(&json!(180)));

    // Stay-awake aliases work cleanly.
    let awake = hub
        .query_domain("idle", "set_stay_awake", json!(true))
        .expect("idle.set_stay_awake");
    assert_eq!(awake.get("stay_awake"), Some(&json!(true)));
    let toggled_awake = hub
        .query_domain("idle", "toggle_stay_awake", serde_json::Value::Null)
        .expect("idle.toggle_stay_awake");
    assert_eq!(toggled_awake.get("stay_awake"), Some(&json!(false)));

    // Background domain mutations bump `ServiceSlice::Background`.
    let bg_rev_before = hub.snapshot().slices.get(ServiceSlice::Background);
    let wall = dir.path().join("wall.png");
    fs::write(&wall, b"fake").expect("write wall");
    let set_res = hub
        .query_domain("background", "set", json!(wall.to_string_lossy()))
        .expect("background.set");
    assert_eq!(set_res.get("transition_active"), Some(&json!(true)));
    assert!(hub.snapshot().slices.get(ServiceSlice::Background) > bg_rev_before);
    let susp = hub
        .query_domain("background", "set_suspended", json!(true))
        .expect("background.set_suspended");
    assert_eq!(susp.get("suspended"), Some(&json!(true)));

    // Clipboard domain mutations persist & bump `ServiceSlice::Clipboard`.
    let clip_rev_before = hub.snapshot().slices.get(ServiceSlice::Clipboard);
    let entry = hub
        .clipboard()
        .record_text("hello wave2", &["text/plain"])
        .expect("record_text")
        .expect("entry recorded");
    assert!(hub.snapshot().slices.get(ServiceSlice::Clipboard) > clip_rev_before);
    let list = hub
        .query_domain("clipboard", "list", serde_json::Value::Null)
        .expect("clipboard.list");
    assert_eq!(list.as_array().map(Vec::len), Some(1));
    let deleted = hub
        .query_domain("clipboard", "delete", json!(entry.id))
        .expect("clipboard.delete");
    assert_eq!(deleted, json!(true));
    assert_eq!(
        hub.query_domain("clipboard", "list", serde_json::Value::Null)
            .expect("list empty")
            .as_array()
            .map(Vec::len),
        Some(0)
    );
    let cleared = hub
        .query_domain("clipboard", "clear", serde_json::Value::Null)
        .expect("clipboard.clear");
    assert_eq!(cleared, json!(true));

    // Polkit domain mutations bump `ServiceSlice::Polkit`.
    let pk_rev_before = hub.snapshot().slices.get(ServiceSlice::Polkit);
    let cookie = hub
        .query_domain("polkit", "unlock_drive", json!(["/dev/nvme0n1p2", "Vault"]))
        .expect("polkit.unlock_drive");
    let cookie_str = cookie.as_str().expect("cookie string").to_owned();
    assert!(hub.snapshot().slices.get(ServiceSlice::Polkit) > pk_rev_before);
    let active = hub
        .query_domain("polkit", "active", serde_json::Value::Null)
        .expect("polkit.active");
    assert_eq!(active.get("cookie"), Some(&json!(cookie_str)));
    let cancelled = hub
        .query_domain("polkit", "cancel", json!(cookie_str))
        .expect("polkit.cancel");
    assert_eq!(cancelled, json!(true));
    assert_eq!(
        hub.query_domain("polkit", "active", serde_json::Value::Null)
            .expect("polkit.active empty"),
        serde_json::Value::Null
    );

    // Bluetooth domain status query works offline cleanly.
    let bt = hub
        .query_domain("bluetooth", "status", serde_json::Value::Null)
        .expect("bluetooth.status");
    assert_eq!(bt.get("available"), Some(&json!(false)));

    // Extended PipeWire read queries work offline cleanly.
    let pw = hub
        .query_domain("pipewire", "audio_status", serde_json::Value::Null)
        .expect("pipewire.audio_status");
    assert_eq!(pw.get("sinks"), Some(&json!([])));
    assert_eq!(
        hub.query_domain("pipewire", "sinks", serde_json::Value::Null)
            .expect("pipewire.sinks"),
        json!([])
    );
    assert_eq!(
        hub.query_domain("pipewire", "sources", serde_json::Value::Null)
            .expect("pipewire.sources"),
        json!([])
    );
    assert_eq!(
        hub.query_domain("pipewire", "streams", serde_json::Value::Null)
            .expect("pipewire.streams"),
        json!([])
    );

    // Native notifications domain mutations bump `ServiceSlice::Notifications` and stay isolated.
    let notif_rev_before = hub.snapshot().slices.get(ServiceSlice::Notifications);
    let sent_id = hub
        .query_domain("notifications", "send_test", serde_json::Value::Null)
        .expect("notifications.send_test");
    assert_eq!(sent_id, json!(1));
    assert!(hub.snapshot().slices.get(ServiceSlice::Notifications) > notif_rev_before);
    assert_eq!(hub.snapshot().notifications.active_toasts.len(), 1);
    assert_eq!(hub.snapshot().notifications.unread_count, 1);

    let dnd_on = hub
        .query_domain("notifications", "toggle_dnd", serde_json::Value::Null)
        .expect("notifications.toggle_dnd");
    assert_eq!(dnd_on, json!(true));
    assert!(hub.snapshot().notifications.dnd);

    let status = hub
        .query_domain("notifications", "status", serde_json::Value::Null)
        .expect("notifications.status");
    assert_eq!(status.get("dnd"), Some(&json!(true)));
    assert_eq!(status.get("active_count"), Some(&json!(1)));
    assert_eq!(status.get("owned_dbus"), Some(&json!(false)));

    let dismissed = hub
        .query_domain("notifications", "dismiss_all", serde_json::Value::Null)
        .expect("notifications.dismiss_all");
    assert_eq!(dismissed, json!([1]));
    assert!(hub.snapshot().notifications.active_toasts.is_empty());

    hub.stop();
}

#[test]
fn match_notification_window_address_follows_pid_desktop_entry_app_name_precedence() {
    let mk =
        |addr: &str, pid: i32, initial_class: &str, class: &str, mapped: bool| HyprlandClientInfo {
            address: addr.to_owned(),
            mapped,
            hidden: false,
            at: (0, 0),
            size: (800, 600),
            workspace_id: 1,
            workspace_name: "1".to_owned(),
            floating: false,
            monitor: 0,
            class: class.to_owned(),
            title: "Window".to_owned(),
            initial_class: initial_class.to_owned(),
            initial_title: "Window".to_owned(),
            pid,
            pinned: false,
            fullscreen: 0,
            fullscreen_client: 0,
        };

    let clients = vec![
        mk("0xunmapped", 999, "firefox", "firefox", false),
        mk("0xff", 1234, "firefox", "firefox", true),
        mk("0xchrome", 2345, "google-chrome", "Google-chrome", true),
        mk("0xdiscord", 3456, "discord", "vesktop", true),
    ];

    // 1. Exact sender_pid takes precedence over desktop_entry and app_name.
    assert_eq!(
        match_notification_window_address(&clients, Some(3456), Some("firefox"), "Google Chrome")
            .as_deref(),
        Some("0xdiscord")
    );
    // Unmapped windows are skipped even on PID match.
    assert_eq!(
        match_notification_window_address(&clients, Some(999), None, "").as_deref(),
        None
    );

    // 2. desktop_entry matches initialClass / class, including reverse-DNS & .desktop suffix.
    assert_eq!(
        match_notification_window_address(
            &clients,
            Some(4242),
            Some("org.mozilla.firefox.desktop"),
            "Discord"
        )
        .as_deref(),
        Some("0xff")
    );

    // 3. app_name fallback matches hyphenated class ("Google Chrome" -> "google-chrome").
    assert_eq!(
        match_notification_window_address(&clients, None, None, "Google Chrome").as_deref(),
        Some("0xchrome")
    );
    assert_eq!(
        match_notification_window_address(&clients, None, None, "UnknownApp"),
        None
    );
}
