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
    assert_eq!(base.hokum, 1);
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

    hub.stop();
}
