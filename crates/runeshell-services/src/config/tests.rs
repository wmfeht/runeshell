use serde_json::{Map, Value, json};

use super::*;

#[test]
fn round_trips_omarchy_shell_json_preserving_order_and_unknown_fields() {
    let raw = r#"{
  "schemaVersion": 3,
  "dock": {
    "visibility": "off",
    "size": 42
  },
  "bar": {
    "position": "top",
    "background": "opaque",
    "customBarFlag": true,
    "layout": {
      "left": [
        { "id": "local.omarchy-startmenu" },
        { "id": "omarchy.workspaces", "showEmpty": true, "slots": 5 }
      ],
      "centerBegin": [
        { "id": "omarchy.indicators", "alwaysShow": false, "items": ["StayAwake", "Dnd"] },
        { "id": "omarchy.weather", "units": "metric" }
      ],
      "center": [
        { "id": "omarchy.clock", "format": "dddd HH:mm", "formatAlt": "d MMMM 'W'ww yyyy", "weekStartDay": 1 }
      ],
      "centerEnd": [
        { "id": "omarchy.elsewhen", "hour24": true, "cities": ["Chicago", "Tokyo"] }
      ],
      "right": [
        { "id": "omarchy.tray", "pinned": ["hokum"], "hidden": [] },
        { "id": "io.github.ilkaydnc.omargb", "themeSync": true, "off": { "kbd": { "mode": "Direct" } } }
      ],
      "tray": [
        { "id": "omarchy.mv7plus" }
      ],
      "futureZone": ["kept"]
    }
  },
  "idle": {
    "screensaver": 150,
    "lock": 300,
    "extraIdle": "preserved"
  },
  "disabledPlugins": [
    "omarchy.notifications",
    "omarchy.osd"
  ],
  "trailingCustomKey": [1, 2, 3]
}"#;

    let parsed = ShellConfig::from_json_str(raw).expect("parse shell.json");
    assert_eq!(parsed.bar.position, BarPosition::Top);
    assert!(parsed.bar.position.is_horizontal());
    assert!(!parsed.bar.position.is_vertical());
    assert_eq!(parsed.bar.background, BarBackground::Opaque);
    assert_eq!(parsed.bar.layout.left.len(), 2);
    assert_eq!(parsed.bar.layout.center_begin.len(), 2);
    assert_eq!(parsed.bar.layout.center.len(), 1);
    assert_eq!(parsed.bar.layout.center_end.len(), 1);
    assert_eq!(parsed.bar.layout.right.len(), 2);
    assert_eq!(parsed.bar.layout.tray.len(), 1);
    assert_eq!(parsed.idle.screensaver, 150);
    assert_eq!(parsed.idle.lock, 300);
    assert!(parsed.is_plugin_disabled("omarchy.notifications"));
    assert!(parsed.is_plugin_disabled("omarchy.osd"));
    assert!(!parsed.is_plugin_disabled("omarchy.clock"));

    // Unknown top-level & nested keys preserved verbatim.
    assert_eq!(parsed.extra.get("schemaVersion"), Some(&json!(3)));
    assert_eq!(
        parsed.extra.get("dock"),
        Some(&json!({"visibility": "off", "size": 42}))
    );
    assert_eq!(
        parsed.extra.get("trailingCustomKey"),
        Some(&json!([1, 2, 3]))
    );
    assert_eq!(parsed.bar.extra.get("customBarFlag"), Some(&json!(true)));
    assert_eq!(
        parsed.bar.layout.extra.get("futureZone"),
        Some(&json!(["kept"]))
    );
    assert_eq!(
        parsed.idle.extra.get("extraIdle"),
        Some(&json!("preserved"))
    );

    // Inline widget setting key order preserved.
    let clock = &parsed.bar.layout.center[0];
    let clock_keys: Vec<&str> = clock.settings.keys().map(String::as_str).collect();
    assert_eq!(clock_keys, vec!["format", "formatAlt", "weekStartDay"]);

    // Round-trip serialize -> deserialize equality + serialized key ordering.
    let serialized = parsed.to_json_string_pretty().expect("serialize");
    let reparsed = ShellConfig::from_json_str(&serialized).expect("reparse");
    assert_eq!(parsed, reparsed);

    let fmt_pos = serialized.find("\"format\"").expect("format key");
    let alt_pos = serialized.find("\"formatAlt\"").expect("formatAlt key");
    let week_pos = serialized
        .find("\"weekStartDay\"")
        .expect("weekStartDay key");
    assert!(fmt_pos < alt_pos && alt_pos < week_pos);
}

#[test]
fn updates_widget_entry_inline_and_saves_atomically() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("omarchy/shell.json");

    let mut cfg = ShellConfig::from_json_str(
        r#"{
          "unrelatedTop": "keep-me",
          "bar": {
            "position": "left",
            "background": "glassy",
            "layout": {
              "center": [
                { "id": "omarchy.clock", "format": "HH:mm", "birthYear": 1990, "weekStartDay": 1 }
              ],
              "tray": [
                { "id": "omarchy.tray-item", "pinned": true }
              ]
            }
          }
        }"#,
    )
    .expect("parse");

    assert!(cfg.bar.position.is_vertical());
    assert_eq!(cfg.bar.background, BarBackground::Glassy);

    let mut patch = Map::new();
    patch.insert("id".to_owned(), json!("attempted-hijack"));
    patch.insert("format".to_owned(), json!("dddd HH:mm"));
    patch.insert("birthYear".to_owned(), Value::Null);
    patch.insert("lifeExpectancy".to_owned(), json!(90));

    assert!(cfg.update_entry_inline("omarchy.clock", &patch));
    assert!(!cfg.update_entry_inline("nonexistent.widget", &patch));

    // Patch also finds entries in the `tray` section.
    let mut tray_patch = Map::new();
    tray_patch.insert("pinned".to_owned(), json!(false));
    assert!(cfg.update_entry_inline("omarchy.tray-item", &tray_patch));

    cfg.save_atomic(&path).expect("save_atomic");

    // No stray temp files remain in the target directory.
    let entries: Vec<PathBuf> = fs::read_dir(path.parent().expect("parent"))
        .expect("read_dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    assert_eq!(entries, vec![path.clone()]);

    let loaded = ShellConfig::load_from_path(&path).expect("reload");
    assert_eq!(loaded.extra.get("unrelatedTop"), Some(&json!("keep-me")));
    let (zone, clock) = loaded
        .bar
        .layout
        .find_entry("omarchy.clock")
        .expect("clock entry");
    assert_eq!(zone, BarZone::Center);
    assert_eq!(clock.id, "omarchy.clock");
    assert_eq!(clock.get("format"), Some(&json!("dddd HH:mm")));
    assert_eq!(clock.get("birthYear"), None);
    assert_eq!(clock.get("lifeExpectancy"), Some(&json!(90)));
    let keys: Vec<&str> = clock.settings.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["format", "weekStartDay", "lifeExpectancy"]);

    let (tray_zone, tray_item) = loaded
        .bar
        .layout
        .find_entry("omarchy.tray-item")
        .expect("tray entry");
    assert_eq!(tray_zone, BarZone::Tray);
    assert_eq!(tray_item.get("pinned"), Some(&json!(false)));
}

#[test]
fn resolves_runeshell_override_over_omarchy_base() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runeshell_dir = dir.path().join("runeshell");
    let omarchy_dir = dir.path().join("omarchy");
    fs::create_dir_all(&runeshell_dir).expect("mkdir runeshell");
    fs::create_dir_all(&omarchy_dir).expect("mkdir omarchy");

    let omarchy_file = omarchy_dir.join("shell.json");
    fs::write(&omarchy_file, "{}").expect("write omarchy");

    // Without runeshell override, falls back to omarchy.
    assert_eq!(
        resolve_override_path(&runeshell_dir, &omarchy_dir, "shell.json"),
        omarchy_file
    );

    // With runeshell override, prefers runeshell.
    let runeshell_file = runeshell_dir.join("shell.json");
    fs::write(&runeshell_file, "{}").expect("write runeshell");
    assert_eq!(
        resolve_override_path(&runeshell_dir, &omarchy_dir, "shell.json"),
        runeshell_file
    );
}

#[test]
fn parses_shell_toml_style_config_and_computes_font_scale() {
    let raw = r##"
[font]
base-size = 15

[hyprland]
active-border-width = 2

[popups]
border-width = 1

[tooltip]
border-width = 1

[launcher]
border-width = 2
border = "#3ee0e8"

[menu]
border-width = 1
border = "accent"

[notifications]
border-width = 3
"##;

    let style = ShellStyleConfig::from_toml_str(raw).expect("parse shell.toml");
    assert!((style.font.base_size - 15.0).abs() < 1e-6);
    assert!((style.font_scale() - 1.25).abs() < 1e-6);
    assert_eq!(style.hyprland.active_border_width, Some(2));
    assert_eq!(style.popups.border_width, Some(1));
    assert_eq!(style.tooltip.border_width, Some(1));
    assert_eq!(style.launcher.border_width, Some(2));
    assert_eq!(style.launcher.border.as_deref(), Some("#3ee0e8"));
    assert_eq!(style.menu.border_width, Some(1));
    assert_eq!(style.menu.border.as_deref(), Some("accent"));
    assert_eq!(style.notifications.border_width, Some(3));

    // Defaults when empty.
    let defaults = ShellStyleConfig::from_toml_str("").expect("parse empty toml");
    assert!((defaults.font.base_size - 12.0).abs() < 1e-6);
    assert!((defaults.font_scale() - 1.0).abs() < 1e-6);
    assert_eq!(defaults.popups.border_width, None);

    // Save atomic round-trip.
    let dir = tempfile::tempdir().expect("tempdir");
    let toml_path = dir.path().join("shell.toml");
    style.save_atomic(&toml_path).expect("save toml");
    let reloaded = ShellStyleConfig::load_from_path(&toml_path).expect("load toml");
    assert_eq!(style, reloaded);
}

#[test]
fn parses_hyprland_geometry_from_getoption_json_responses() {
    let rounding = json!({ "option": "decoration:rounding", "int": 6, "set": true });
    let gaps_out = json!({ "option": "general:gaps_out", "custom": "10 12 10 12", "set": true });
    let animations = json!({ "option": "animations:enabled", "int": 0, "set": true });
    let active_border = json!({
        "option": "general:col.active_border",
        "custom": "rgba(3ee0e8ee) rgba(00ff99ee) 45deg",
        "set": true
    });
    let border_size = json!({ "option": "general:border_size", "int": 2, "set": true });

    let geom = HyprlandGeometry::from_options(
        Some(&rounding),
        Some(&gaps_out),
        Some(&animations),
        Some(&active_border),
        Some(&border_size),
    );
    assert!((geom.corner_radius - 6.0).abs() < 1e-6);
    assert!((geom.gaps_out - 10.0).abs() < 1e-6);
    assert!(!geom.animations_enabled);
    assert_eq!(
        geom.active_border.as_deref(),
        Some("rgba(3ee0e8ee) rgba(00ff99ee) 45deg")
    );
    assert_eq!(geom.active_border_size, Some(2));

    // Integer gaps_out + empty custom string falls through to `int`, and missing options default cleanly.
    let int_gaps = json!({ "option": "general:gaps_out", "custom": "", "int": 4, "set": true });
    let partial = HyprlandGeometry::from_options(None, Some(&int_gaps), None, None, None);
    assert!((partial.corner_radius - 0.0).abs() < 1e-6);
    assert!((partial.gaps_out - 4.0).abs() < 1e-6);
    assert!(partial.animations_enabled);
    assert_eq!(partial.active_border, None);
    assert_eq!(partial.active_border_size, None);
}

#[test]
fn runeshell_owned_plugins_overrides_disabled_plugins_and_round_trips() {
    let raw = r#"{
  "disabledPlugins": [
    "omarchy.notifications",
    "felixzsh.key-visualizer",
    "io.github.ilkaydnc.omargb"
  ],
  "runeshellOwnedPlugins": [
    "felixzsh.key-visualizer",
    "io.github.ilkaydnc.omargb"
  ]
}"#;

    let mut cfg = ShellConfig::from_json_str(raw).expect("parse shell.json");
    assert!(cfg.is_plugin_disabled("omarchy.notifications"));
    assert!(
        !cfg.is_plugin_disabled("felixzsh.key-visualizer"),
        "owned plugin must remain enabled in RuneShell even when listed in disabledPlugins"
    );
    assert!(
        !cfg.is_plugin_disabled("io.github.ilkaydnc.omargb"),
        "owned plugin must remain enabled in RuneShell even when listed in disabledPlugins"
    );
    assert!(!cfg.is_plugin_disabled("omarchy.clock"));

    // Round-trip preserves `runeshellOwnedPlugins` camelCase key.
    let serialized = cfg.to_json_string_pretty().expect("serialize");
    assert!(serialized.contains("\"runeshellOwnedPlugins\""));
    let reparsed = ShellConfig::from_json_str(&serialized).expect("reparse");
    assert_eq!(cfg, reparsed);

    // Calling set_plugin_disabled(owned, false) keeps Quickshell suppression intact.
    cfg.set_plugin_disabled("felixzsh.key-visualizer", false);
    assert!(!cfg.is_plugin_disabled("felixzsh.key-visualizer"));
    assert!(
        cfg.disabled_plugins
            .iter()
            .any(|id| id == "felixzsh.key-visualizer")
    );
    assert!(
        cfg.runeshell_owned_plugins
            .iter()
            .any(|id| id == "felixzsh.key-visualizer")
    );

    // Explicitly disabling an owned plugin removes ownership so RuneShell disables it too.
    cfg.set_plugin_disabled("felixzsh.key-visualizer", true);
    assert!(cfg.is_plugin_disabled("felixzsh.key-visualizer"));
    assert!(
        !cfg.runeshell_owned_plugins
            .iter()
            .any(|id| id == "felixzsh.key-visualizer")
    );
    assert_eq!(
        cfg.disabled_plugins
            .iter()
            .filter(|id| id.as_str() == "felixzsh.key-visualizer")
            .count(),
        1
    );

    // Re-enabling a non-owned disabled plugin removes it from disabledPlugins.
    cfg.set_plugin_disabled("omarchy.notifications", false);
    assert!(!cfg.is_plugin_disabled("omarchy.notifications"));
    assert!(
        !cfg.disabled_plugins
            .iter()
            .any(|id| id == "omarchy.notifications")
    );

    // When `runeshellOwnedPlugins` is empty, it is omitted from serialized JSON.
    cfg.set_plugin_disabled("io.github.ilkaydnc.omargb", true);
    assert!(cfg.runeshell_owned_plugins.is_empty());
    let serialized_empty = cfg.to_json_string_pretty().expect("serialize empty owned");
    assert!(!serialized_empty.contains("runeshellOwnedPlugins"));
}

#[test]
fn set_plugin_disabled_re_enables_quickshell_deduped_plugins_with_or_without_runeshell_bar() {
    // 1. With `bar.id == "local.runeshell-bar"`, disabling then re-enabling a Quickshell-deduped
    //    plugin re-records it in `runeshellOwnedPlugins` and keeps it in `disabledPlugins`.
    let mut owned_bar_cfg = ShellConfig::from_json_str(
        r#"{
  "bar": { "id": "local.runeshell-bar" },
  "disabledPlugins": ["omarchy.notifications", "felixzsh.key-visualizer", "io.github.ilkaydnc.omargb"],
  "runeshellOwnedPlugins": ["felixzsh.key-visualizer", "io.github.ilkaydnc.omargb"]
}"#,
    )
    .expect("parse runeshell-bar config");

    assert_eq!(owned_bar_cfg.bar.id(), Some("local.runeshell-bar"));
    owned_bar_cfg.set_plugin_disabled("felixzsh.key-visualizer", true);
    assert!(owned_bar_cfg.is_plugin_disabled("felixzsh.key-visualizer"));
    assert!(
        !owned_bar_cfg
            .runeshell_owned_plugins
            .iter()
            .any(|id| id == "felixzsh.key-visualizer")
    );
    assert!(
        owned_bar_cfg
            .disabled_plugins
            .iter()
            .any(|id| id == "felixzsh.key-visualizer")
    );

    owned_bar_cfg.set_plugin_disabled("felixzsh.key-visualizer", false);
    assert!(!owned_bar_cfg.is_plugin_disabled("felixzsh.key-visualizer"));
    assert!(
        owned_bar_cfg
            .runeshell_owned_plugins
            .iter()
            .any(|id| id == "felixzsh.key-visualizer"),
        "re-enabling under local.runeshell-bar must restore ownership"
    );
    assert!(
        owned_bar_cfg
            .disabled_plugins
            .iter()
            .any(|id| id == "felixzsh.key-visualizer"),
        "re-enabling under local.runeshell-bar must keep Quickshell duplicate suppressed"
    );
    assert_eq!(
        owned_bar_cfg
            .disabled_plugins
            .iter()
            .filter(|id| id.as_str() == "felixzsh.key-visualizer")
            .count(),
        1
    );

    // Non-deduped plugins are simply removed from disabledPlugins when re-enabled.
    owned_bar_cfg.set_plugin_disabled("omarchy.notifications", false);
    assert!(!owned_bar_cfg.is_plugin_disabled("omarchy.notifications"));
    assert!(
        !owned_bar_cfg
            .disabled_plugins
            .iter()
            .any(|id| id == "omarchy.notifications")
    );
    assert!(
        !owned_bar_cfg
            .runeshell_owned_plugins
            .iter()
            .any(|id| id == "omarchy.notifications")
    );

    // 2. With stock `bar.id == "omarchy.bar"`, disabling then re-enabling removes the plugin from
    //    `disabledPlugins` without re-adding `runeshellOwnedPlugins`.
    let mut stock_bar_cfg = ShellConfig::from_json_str(
        r#"{
  "bar": { "id": "omarchy.bar" },
  "disabledPlugins": ["felixzsh.key-visualizer"],
  "runeshellOwnedPlugins": ["felixzsh.key-visualizer"]
}"#,
    )
    .expect("parse omarchy.bar config");

    assert_eq!(stock_bar_cfg.bar.id(), Some("omarchy.bar"));
    stock_bar_cfg.set_plugin_disabled("felixzsh.key-visualizer", true);
    assert!(stock_bar_cfg.is_plugin_disabled("felixzsh.key-visualizer"));
    assert!(stock_bar_cfg.runeshell_owned_plugins.is_empty());

    stock_bar_cfg.set_plugin_disabled("felixzsh.key-visualizer", false);
    assert!(!stock_bar_cfg.is_plugin_disabled("felixzsh.key-visualizer"));
    assert!(
        !stock_bar_cfg
            .disabled_plugins
            .iter()
            .any(|id| id == "felixzsh.key-visualizer"),
        "re-enabling under stock omarchy.bar must remove from disabledPlugins"
    );
    assert!(
        stock_bar_cfg.runeshell_owned_plugins.is_empty(),
        "re-enabling under stock omarchy.bar must not add to runeshellOwnedPlugins"
    );
}

#[test]
fn notifications_config_defaults_clamping_and_lossless_round_trip() {
    // Missing "notifications" section yields approved defaults and omits key on serialize.
    let minimal = ShellConfig::from_json_str("{}").expect("parse empty shell.json");
    assert!(minimal.notifications.is_none());
    let eff = minimal.effective_notifications();
    assert_eq!(eff.anchor, NotificationAnchor::TopRight);
    assert!(eff.anchor.is_top());
    assert!(!eff.anchor.is_bottom());
    assert_eq!(eff.width, 344);
    assert_eq!(eff.max_visible, 4);
    assert_eq!(eff.default_timeout_ms, 8000);
    assert_eq!(eff.low_timeout_ms, 5000);
    assert_eq!(eff.critical_timeout_ms, 0);
    assert!(eff.pause_on_hover);
    assert!(eff.quiet_on_fullscreen);
    assert!(eff.critical_bypasses_dnd);
    assert!(eff.group_by_app);
    assert!(!eff.sound_enabled);
    assert_eq!(eff.history_limit, 100);
    assert!(eff.persist_history);
    assert!(eff.muted_apps.is_empty());
    assert!(eff.rules.is_empty());
    let serialized_minimal = minimal.to_json_string_pretty().expect("serialize");
    assert!(!serialized_minimal.contains("\"notifications\""));

    // Custom values, out-of-range clamping, rules, and unknown keys round-trip losslessly.
    let raw = r#"{
  "notifications": {
    "anchor": "bottom-left",
    "width": 999,
    "maxVisible": 99,
    "defaultTimeoutMs": 200,
    "lowTimeoutMs": 999999,
    "criticalTimeoutMs": 500,
    "pauseOnHover": false,
    "quietOnFullscreen": false,
    "criticalBypassesDnd": false,
    "groupByApp": false,
    "soundEnabled": true,
    "historyLimit": 5,
    "persistHistory": false,
    "mutedApps": ["Slack", "Discord"],
    "rules": [
      {
        "appName": "systemd*",
        "urgency": "critical",
        "bypassDnd": true,
        "timeoutMs": 12000,
        "customRuleMeta": "kept"
      }
    ],
    "futureNotifKnob": { "nested": true }
  }
}"#;
    let parsed = ShellConfig::from_json_str(raw).expect("parse notifications config");
    let raw_notif = parsed
        .notifications
        .as_ref()
        .expect("notifications present");
    assert_eq!(raw_notif.anchor, NotificationAnchor::BottomLeft);
    assert!(raw_notif.anchor.is_bottom());
    assert_eq!(
        raw_notif.extra.get("futureNotifKnob"),
        Some(&json!({ "nested": true }))
    );
    assert_eq!(raw_notif.rules.len(), 1);
    assert_eq!(
        raw_notif.rules[0].extra.get("customRuleMeta"),
        Some(&json!("kept"))
    );

    let clamped = parsed.effective_notifications();
    assert_eq!(clamped.width, 440);
    assert_eq!(clamped.max_visible, 8);
    assert_eq!(clamped.default_timeout_ms, 1000);
    assert_eq!(clamped.low_timeout_ms, 30000);
    assert_eq!(clamped.critical_timeout_ms, 1000);
    assert_eq!(clamped.history_limit, 20);
    assert!(!clamped.pause_on_hover);
    assert!(!clamped.quiet_on_fullscreen);
    assert!(!clamped.critical_bypasses_dnd);
    assert!(!clamped.group_by_app);
    assert!(clamped.sound_enabled);
    assert!(!clamped.persist_history);
    assert_eq!(clamped.muted_apps, vec!["Slack", "Discord"]);

    // Round-trip preserves original fields and unknown extra maps.
    let serialized = parsed.to_json_string_pretty().expect("serialize");
    let reparsed = ShellConfig::from_json_str(&serialized).expect("reparse");
    assert_eq!(parsed, reparsed);

    // Verify all 6 anchors deserialize cleanly.
    for (wire, expected) in [
        ("top-right", NotificationAnchor::TopRight),
        ("top-center", NotificationAnchor::TopCenter),
        ("top-left", NotificationAnchor::TopLeft),
        ("bottom-right", NotificationAnchor::BottomRight),
        ("bottom-center", NotificationAnchor::BottomCenter),
        ("bottom-left", NotificationAnchor::BottomLeft),
    ] {
        let anchor: NotificationAnchor =
            serde_json::from_str(&format!("\"{wire}\"")).expect("parse anchor");
        assert_eq!(anchor, expected);
    }
}
