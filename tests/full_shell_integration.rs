//! Full end-to-end headless integration test suite for the unified RuneShell runtime (`WI-23`).
//!
//! Boots an offline [`ServiceHub`], [`RealHostBridge`], [`ExtensionManager`] loading all bundled
//! `.luau` extensions from `./extensions/`, [`ShellControllerSettingsHost`], [`LuauStatusBar`],
//! [`LuauPanelSurface`], and [`LuauHudSurface`], verifying zero load errors, schema-driven
//! settings introspection, 5-zone + tray bar rendering, panel/HUD rendering, IPC dispatch, and
//! `omarchy-startmenu` `argv[0]` shim translation without touching Wayland, Hyprland, or host
//! user config directories.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use runeshell::cli::{
    discover_bundled_extensions_dir_with, is_startmenu_shim_argv0, parse_picker_args,
    parse_settings_args, parse_startmenu_shim_args,
};
use runeshell_components::{
    ExtensionActionSink, LuauActionSink, LuauHudSurface, LuauModalSurface, LuauPanelSurface,
    LuauStatusBar,
};
use runeshell_core::{
    ActiveModal, ActiveModalState, BarEdge, BarSection, DisplayCutouts, FOCUS_PRIME_DURATION,
    KeyboardPanelSpec, LogicalRect, PopoutKind, PopupCoordinator, RealHostBridge,
    RuntimeShellSettings, ShellControllerSettingsHost, ShellPrefs, SurfaceContext,
};
use runeshell_ipc::Request;
use runeshell_luau::{ExtensionManager, ExtensionStatus, HostBridge, ModalCtx, ViewNode, XdgPaths};
use runeshell_services::{
    BarBackground, BarLayout, BarPosition, ServiceHub, ShellConfig, ThemeSource, WidgetEntry,
};
use serde_json::json;
use startmenu_app::settings::{ExtensionHealth, ShellSettingsHost};

/// All 28 real bundled `.luau` extensions forming the complete Quickshell-free RuneShell suite.
const ALL_BUNDLED_EXTENSION_IDS: &[&str] = &[
    "local.omarchy-startmenu",
    "omarchy.workspaces",
    "omarchy.indicators",
    "omarchy.weather",
    "felixzsh.key-visualizer",
    "omarchy.system-update",
    "omarchy.clock",
    "omarchy.elsewhen",
    "omarchy.tray",
    "omarchy.keyboard-layout",
    "omarchy.media",
    "omarchy.network",
    "omarchy.mv7plus",
    "omarchy.power",
    "omarchy.monitor",
    "io.github.ilkaydnc.omargb",
    "omarchy.theme-picker",
    "omarchy.background-picker",
    "runeshell.agents",
    "runeshell.audio",
    "runeshell.bluetooth",
    "runeshell.clipboard",
    "runeshell.emojis",
    "runeshell.menu-dialog",
    "runeshell.notifications",
    "runeshell.osd",
    "runeshell.polkit",
    "runeshell.reminders",
];

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("extensions")
}

fn build_omarchy_parity_shell_config() -> ShellConfig {
    let mut cfg = ShellConfig::default();
    cfg.bar.position = BarPosition::Top;
    cfg.bar.background = BarBackground::Opaque;
    cfg.bar.layout = BarLayout {
        left: vec![
            WidgetEntry::new("local.omarchy-startmenu"),
            WidgetEntry::new("omarchy.workspaces"),
        ],
        center_begin: vec![
            WidgetEntry::new("omarchy.indicators"),
            WidgetEntry::new("omarchy.weather"),
            WidgetEntry::new("felixzsh.key-visualizer"),
            WidgetEntry::new("omarchy.system-update"),
        ],
        center: vec![WidgetEntry::new("omarchy.clock")],
        center_end: vec![WidgetEntry::new("omarchy.elsewhen")],
        right: vec![
            WidgetEntry::new("omarchy.tray"),
            WidgetEntry::new("omarchy.keyboard-layout"),
            WidgetEntry::new("omarchy.media"),
            WidgetEntry::new("omarchy.network"),
            WidgetEntry::new("runeshell.audio"),
            WidgetEntry::new("runeshell.bluetooth"),
            WidgetEntry::new("runeshell.notifications"),
            WidgetEntry::new("runeshell.agents"),
            WidgetEntry::new("omarchy.mv7plus"),
            WidgetEntry::new("omarchy.power"),
            WidgetEntry::new("omarchy.monitor"),
            WidgetEntry::new("io.github.ilkaydnc.omargb"),
        ],
        tray: vec![WidgetEntry::new("omarchy.system-update")],
        ..BarLayout::default()
    };
    cfg
}

fn contains_error_badge(node: &ViewNode) -> bool {
    match node {
        ViewNode::BarIconButton { props, .. } => props
            .events
            .key
            .as_deref()
            .is_some_and(|k| k.starts_with("error:")),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => children.iter().any(contains_error_badge),
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            trailing.as_deref().is_some_and(contains_error_badge)
        }
        _ => false,
    }
}

fn make_surface_context(
    hub: &ServiceHub,
    surface_id: &'static str,
    active_popout_owner: Option<String>,
) -> SurfaceContext {
    SurfaceContext {
        surface_id,
        snapshot: hub.snapshot(),
        prefs: ShellPrefs::default(),
        visible_surfaces: BTreeSet::from(["status-bar".to_owned(), "luau-hud".to_owned()]),
        preview_mode: false,
        socket_label: "test.sock".to_owned(),
        monitor_name: Some("DP-1".to_owned()),
        monitor_global_id: Some(1),
        monitor_size: (1920.0, 1080.0),
        floating_margins: (10.0, 8.0),
        bar_hidden: false,
        under_fullscreen: false,
        active_popout_owner,
        elapsed_secs: 0.0,
    }
}

#[test]
fn full_bundled_extension_suite_loads_renders_bar_panels_hud_settings_and_ipc() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let shell_json = dir.path().join("shell.json");
    let shell_toml = dir.path().join("shell.toml");
    let theme_dir = dir.path().join("theme");

    let parity_cfg = build_omarchy_parity_shell_config();
    parity_cfg
        .save_atomic(&shell_json)
        .expect("write Omarchy parity shell.json");

    let hub = ServiceHub::with_explicit_paths(
        ThemeSource::Bundled {
            id: "tokyo-night".to_owned(),
        },
        true,
        shell_json.clone(),
        shell_toml.clone(),
        theme_dir,
    );

    let bridge = Arc::new(
        RealHostBridge::new(hub.clone())
            .with_shell_json_path(shell_json.clone())
            .with_xdg_paths(XdgPaths {
                home: dir.path().display().to_string(),
                config_home: dir.path().join("config").display().to_string(),
                state_home: dir.path().join("state").display().to_string(),
                cache_home: dir.path().join("cache").display().to_string(),
                data_home: dir.path().join("data").display().to_string(),
                runtime_dir: Some(dir.path().join("runtime").display().to_string()),
            }),
    );

    let ext_dir = bundled_extensions_dir();
    assert!(
        ext_dir.is_dir(),
        "bundled extensions directory must exist at {}",
        ext_dir.display()
    );

    let extensions = Arc::new(Mutex::new(
        ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Some(ext_dir),
            None,
        )
        .with_interrupt_budget(Duration::from_millis(250)),
    ));
    bridge.attach_extensions(Arc::downgrade(&extensions));

    // 1. Discover and load ALL bundled extensions — assert zero errors and every extension Active.
    let load_errors = {
        let mut mgr = extensions.lock().expect("lock extensions");
        mgr.discover_and_load()
    };
    assert!(
        load_errors.is_empty(),
        "expected 0 load errors across bundled extensions, got: {load_errors:?}"
    );

    {
        let mgr = extensions.lock().expect("lock extensions");
        let summaries = mgr.list_extensions();
        assert_eq!(
            summaries.len(),
            ALL_BUNDLED_EXTENSION_IDS.len(),
            "expected all {} bundled extensions to load",
            ALL_BUNDLED_EXTENSION_IDS.len()
        );
        for &expected_id in ALL_BUNDLED_EXTENSION_IDS {
            let status = mgr.extension_status(expected_id);
            assert_eq!(
                status,
                Some(&ExtensionStatus::Active),
                "extension `{expected_id}` must be Active, got {status:?}"
            );
        }
    }

    // 2. Unified Settings bridge lists all extensions with valid `settings_schema` descriptors.
    let settings_host = ShellControllerSettingsHost::new(
        Weak::new(),
        hub.clone(),
        Some(Arc::clone(&extensions)),
        Arc::new(Mutex::new(RuntimeShellSettings::default())),
        "/tmp/runeshell-integration.sock".to_owned(),
    )
    .with_config_paths(shell_json.clone(), shell_toml);

    let listed = settings_host.list_extensions();
    assert_eq!(listed.len(), ALL_BUNDLED_EXTENSION_IDS.len());
    for desc in &listed {
        assert_eq!(
            desc.status,
            ExtensionHealth::Active,
            "settings descriptor for `{}` should be Active",
            desc.id
        );
        assert!(!desc.name.is_empty(), "`{}` missing display name", desc.id);
    }
    for schema_owner in [
        "omarchy.clock",
        "omarchy.indicators",
        "omarchy.weather",
        "omarchy.elsewhen",
        "omarchy.tray",
        "omarchy.media",
        "omarchy.network",
        "omarchy.monitor",
        "omarchy.power",
        "io.github.ilkaydnc.omargb",
        "felixzsh.key-visualizer",
        "runeshell.agents",
        "runeshell.audio",
        "runeshell.bluetooth",
        "runeshell.clipboard",
        "runeshell.emojis",
        "runeshell.notifications",
        "runeshell.osd",
    ] {
        let desc = listed
            .iter()
            .find(|e| e.id == schema_owner)
            .unwrap_or_else(|| panic!("missing settings descriptor for `{schema_owner}`"));
        assert!(
            !desc.schema.is_empty(),
            "extension `{schema_owner}` should expose non-empty settings_schema"
        );
    }

    // Persist an extension setting round-trip through SettingsHost -> shell.json -> on_config_changed.
    settings_host
        .update_extension_setting("omarchy.clock", "format", json!("HH:mm"))
        .expect("persist clock format via SettingsHost");
    let reloaded_cfg = ShellConfig::load_from_path(&shell_json).expect("reload shell.json");
    assert_eq!(
        reloaded_cfg
            .bar
            .layout
            .find_entry("omarchy.clock")
            .and_then(|(_, e)| e.get("format")),
        Some(&json!("HH:mm"))
    );

    // 3. Render `LuauStatusBar` across all 5 zones + `tray` with the full Omarchy-parity config.
    let sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(Arc::clone(&extensions)));
    let bar = LuauStatusBar::new(Arc::clone(&extensions), Arc::clone(&sink))
        .with_cutouts(DisplayCutouts::default());
    let bar_ctx = make_surface_context(&hub, "status-bar", None);

    let zones = bar.collect_zone_nodes(&bar_ctx);
    let left_ids: Vec<&str> = zones.left.iter().map(|(id, _)| id.as_str()).collect();
    let center_begin_ids: Vec<&str> = zones
        .center_begin
        .iter()
        .map(|(id, _)| id.as_str())
        .collect();
    let center_ids: Vec<&str> = zones.center.iter().map(|(id, _)| id.as_str()).collect();
    let center_end_ids: Vec<&str> = zones.center_end.iter().map(|(id, _)| id.as_str()).collect();
    let right_ids: Vec<&str> = zones.right.iter().map(|(id, _)| id.as_str()).collect();

    assert!(left_ids.contains(&"local.omarchy-startmenu"));
    assert!(left_ids.contains(&"omarchy.workspaces"));
    assert!(center_begin_ids.contains(&"omarchy.indicators"));
    assert!(center_begin_ids.contains(&"felixzsh.key-visualizer"));
    assert_eq!(center_ids, vec!["omarchy.clock"]);
    assert_eq!(center_end_ids, vec!["omarchy.elsewhen"]);
    assert!(right_ids.contains(&"omarchy.tray"));
    assert!(right_ids.contains(&"omarchy.network"));
    assert!(right_ids.contains(&"runeshell.audio"));
    assert!(right_ids.contains(&"runeshell.bluetooth"));
    assert!(right_ids.contains(&"runeshell.notifications"));
    assert!(right_ids.contains(&"omarchy.monitor"));
    assert!(right_ids.contains(&"io.github.ilkaydnc.omargb"));

    // Assert zero `ErrorBadge` nodes across every rendered zone!
    for (zone_name, nodes) in [
        ("left", &zones.left),
        ("centerBegin", &zones.center_begin),
        ("center", &zones.center),
        ("centerEnd", &zones.center_end),
        ("right", &zones.right),
        ("tray", &zones.tray),
    ] {
        for (ext_id, node) in nodes {
            assert!(
                !contains_error_badge(node),
                "unexpected ErrorBadge in zone `{zone_name}` for extension `{ext_id}`: {node:?}"
            );
        }
    }

    // Lower full 5-zone bar into Rune `El` without panicking.
    let _bar_el = bar.compose_bar_el(&bar_ctx);

    // 4. Render `LuauPanelSurface` for panel-capable extensions & `LuauHudSurface` for overlays.
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let panel_surface = LuauPanelSurface::new(
        Arc::clone(&extensions),
        Arc::clone(&sink),
        Arc::clone(&popups),
    );
    let now = Instant::now();
    for panel_ext in [
        "omarchy.clock",
        "omarchy.elsewhen",
        "omarchy.weather",
        "omarchy.network",
        "omarchy.monitor",
        "io.github.ilkaydnc.omargb",
        "felixzsh.key-visualizer",
        "runeshell.agents",
        "runeshell.audio",
        "runeshell.bluetooth",
        "runeshell.notifications",
    ] {
        popups.lock().expect("lock popups").request_popout(
            PopoutKind::KeyboardPanel(KeyboardPanelSpec {
                owner_id: panel_ext.to_owned(),
                namespace: format!("runeshell-panel-{panel_ext}"),
                section: BarSection::Center,
                anchor_rect: LogicalRect {
                    x: 900.0,
                    y: 0.0,
                    width: 48.0,
                    height: 26.0,
                },
                card_size: (420.0, 560.0),
                bar_edge: BarEdge::Top,
                bar_thickness: 26.0,
                gaps_out: 8.0,
                monitor_size: (1920.0, 1080.0),
                monitor_global_id: Some(1),
                focus_prime_duration: FOCUS_PRIME_DURATION,
            }),
            false,
            now,
        );
        let panel_ctx = make_surface_context(&hub, "luau-panel", Some(panel_ext.to_owned()));
        let rendered = panel_surface
            .render_active_panel_node(&panel_ctx)
            .unwrap_or_else(|| panic!("expected panel ViewNode from `{panel_ext}`"));
        assert_eq!(rendered.0, panel_ext);
        assert!(
            !contains_error_badge(&rendered.1),
            "unexpected ErrorBadge rendering panel for `{panel_ext}`"
        );
        let _panel_el = panel_surface.compose_panel_el(&panel_ctx);
    }

    // Also render `LuauHudSurface` (`felixzsh.key-visualizer` fullscreen HUD overlay).
    let hud_surface = LuauHudSurface::new(Arc::clone(&extensions), Arc::clone(&sink));
    let hud_ctx = make_surface_context(&hub, "luau-hud", None);
    let hud_nodes = hud_surface.collect_overlay_nodes(&hud_ctx);
    for (ext_id, node) in &hud_nodes {
        assert!(
            !contains_error_badge(node),
            "unexpected ErrorBadge rendering HUD overlay for `{ext_id}`"
        );
    }
    let _hud_el = hud_surface.compose_hud_el(&hud_ctx);

    // 4b. Open and render both standalone modal picker extensions (`omarchy.theme-picker` &
    //     `omarchy.background-picker`) through `LuauModalSurface`.
    let active_modal: ActiveModalState = Arc::new(Mutex::new(None));
    let modal_surface = LuauModalSurface::new(
        Arc::clone(&extensions),
        Arc::clone(&sink),
        Arc::clone(&active_modal),
    );
    let modal_surface_ctx = make_surface_context(&hub, "luau-modal", None);
    for (gen_idx, (alias, expected_id)) in [
        ("picker.theme", "omarchy.theme-picker"),
        ("picker.background", "omarchy.background-picker"),
        ("clipboard", "runeshell.clipboard"),
        ("emojis", "runeshell.emojis"),
        ("reminders", "runeshell.reminders"),
        ("menu-dialog", "runeshell.menu-dialog"),
        ("polkit", "runeshell.polkit"),
    ]
    .into_iter()
    .enumerate()
    {
        let (resolved_id, spec) = {
            let mgr = extensions.lock().expect("lock extensions");
            let id = mgr
                .resolve_modal_id(alias)
                .unwrap_or_else(|| panic!("expected modal alias `{alias}` to resolve"));
            assert_eq!(id, expected_id);
            let spec = mgr
                .modal_spec(&id)
                .unwrap_or_else(|| panic!("expected ModalSpec for `{id}`"));
            (id, spec)
        };
        let modal_ctx = ModalCtx {
            monitor_name: "DP-1".to_owned(),
            monitor_width: 1920,
            monitor_height: 1080,
            scale: 1.0,
            font_scale: 1.0,
            corner_radius: 8.0,
            reduce_motion: false,
            is_light: false,
            open_generation: (gen_idx + 1) as u64,
            args: json!({}),
        };
        let outcome = {
            let mut mgr = extensions.lock().expect("lock extensions");
            mgr.on_modal_open(&resolved_id, json!({}), &modal_ctx)
                .expect("on_modal_open outcome")
        };
        assert!(!outcome.cancel, "modal `{resolved_id}` should open cleanly");
        *active_modal.lock().expect("lock active_modal") = Some(ActiveModal {
            ext_id: resolved_id.clone(),
            spec,
            open_generation: modal_ctx.open_generation,
            args: json!({}),
            monitor_global_id: Some(1),
            monitor_name: Some("DP-1".to_owned()),
        });
        let modal_node = {
            let mut mgr = extensions.lock().expect("lock extensions");
            mgr.render_modal(&resolved_id, &modal_ctx)
                .expect("rendered modal ViewNode")
        };
        assert!(
            !contains_error_badge(&modal_node),
            "unexpected ErrorBadge rendering modal `{resolved_id}`"
        );
        let _modal_el = modal_surface.compose_modal_el(&modal_surface_ctx);
        {
            let mut mgr = extensions.lock().expect("lock extensions");
            mgr.on_modal_close(&resolved_id, "escape");
        }
        *active_modal.lock().expect("lock active_modal") = None;
    }

    // 5. Verify IPC dispatch across key extension targets.
    {
        let mut mgr = extensions.lock().expect("lock extensions");
        for (target, action, args) in [
            ("omarchy.clock", "toggle", vec![]),
            ("omarchy.indicators", "refresh", vec![]),
            ("nightlight", "status", vec![]),
            ("idle", "status", vec![]),
            ("omargb", "status", vec![]),
            ("key-visualizer", "status", vec![]),
            ("media", "status", vec![]),
            ("omarchy.elsewhen", "status", vec![]),
            ("omarchy.weather", "status", vec![]),
            ("omarchy.workspaces", "refresh", vec![]),
            ("runeshell.agents", "status", vec![]),
            ("runeshell.audio", "status", vec![]),
            ("runeshell.bluetooth", "status", vec![]),
            ("osd", "ping", vec![]),
        ] {
            let res = mgr.on_ipc(target, action, args);
            assert!(res.is_ok(), "IPC call `{target}.{action}` failed: {res:?}");
        }

        // Verify all 27 extensions remain healthy Active after renders & IPC!
        for &expected_id in ALL_BUNDLED_EXTENSION_IDS {
            assert_eq!(
                mgr.extension_status(expected_id),
                Some(&ExtensionStatus::Active),
                "extension `{expected_id}` entered error state after rendering/IPC"
            );
        }
    }

    bridge.shutdown();
    hub.stop();
}

#[test]
fn startmenu_argv0_shim_and_cli_parsing_translate_all_commands() {
    assert!(is_startmenu_shim_argv0("omarchy-startmenu"));
    assert!(is_startmenu_shim_argv0("/usr/bin/omarchy-startmenu"));
    assert!(is_startmenu_shim_argv0(
        "./target/release/omarchy-startmenu"
    ));
    assert!(!is_startmenu_shim_argv0("/usr/bin/runeshell"));
    assert!(!is_startmenu_shim_argv0("runeshell"));

    let s = |vals: &[&str]| vals.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();

    assert_eq!(
        parse_startmenu_shim_args(&s(&["toggle"]))
            .expect("toggle")
            .request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "toggle".to_owned(),
            args: vec![],
        }
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["toggle", "apps"]))
            .expect("toggle apps")
            .request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "toggle".to_owned(),
            args: vec!["apps".to_owned()],
        }
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["summon", "files"]))
            .expect("summon files")
            .request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "summon".to_owned(),
            args: vec!["files".to_owned()],
        }
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["close"]))
            .expect("close")
            .request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "close".to_owned(),
            args: vec![],
        }
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["refresh"]))
            .expect("refresh")
            .request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "refresh".to_owned(),
            args: vec![],
        }
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["pin", "firefox"]))
            .expect("pin")
            .request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "pin".to_owned(),
            args: vec!["firefox".to_owned()],
        }
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["unpin", "firefox"]))
            .expect("unpin")
            .request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "unpin".to_owned(),
            args: vec!["firefox".to_owned()],
        }
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["settings"]))
            .expect("settings")
            .request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "settings".to_owned(),
            args: vec![],
        }
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["settings", "bar"]))
            .expect("settings bar")
            .request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "settings".to_owned(),
            args: vec!["bar".to_owned()],
        }
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["ping"]))
            .expect("ping")
            .request,
        Request::Ping
    );
    assert_eq!(
        parse_startmenu_shim_args(&s(&["quit"]))
            .expect("quit")
            .request,
        Request::Quit
    );

    let with_sock = parse_startmenu_shim_args(&s(&["--socket", "/tmp/dev.sock", "toggle", "root"]))
        .expect("with socket");
    assert_eq!(with_sock.socket, Some(PathBuf::from("/tmp/dev.sock")));
    assert_eq!(
        with_sock.request,
        Request::Dispatch {
            target: "launcher".to_owned(),
            action: "toggle".to_owned(),
            args: vec!["root".to_owned()],
        }
    );

    // `runeshell settings [page]` CLI translation.
    let settings_default = parse_settings_args(&s(&[])).expect("settings default");
    assert_eq!(
        settings_default.request,
        Request::Dispatch {
            target: "shell".to_owned(),
            action: "settings".to_owned(),
            args: vec![],
        }
    );
    let settings_page =
        parse_settings_args(&s(&["--socket", "/tmp/s.sock", "extensions"])).expect("settings page");
    assert_eq!(settings_page.socket, Some(PathBuf::from("/tmp/s.sock")));
    assert_eq!(
        settings_page.request,
        Request::Dispatch {
            target: "shell".to_owned(),
            action: "settings".to_owned(),
            args: vec!["extensions".to_owned()],
        }
    );

    // `runeshell picker theme|background` CLI translation.
    let picker_theme = parse_picker_args(&s(&[
        "theme",
        "--socket",
        "/tmp/p.sock",
        "--filter",
        "nord",
    ]))
    .expect("picker theme");
    assert_eq!(picker_theme.socket, Some(PathBuf::from("/tmp/p.sock")));
    assert_eq!(
        picker_theme.request,
        Request::Dispatch {
            target: "shell".to_owned(),
            action: "open-modal".to_owned(),
            args: vec![
                "omarchy.theme-picker".to_owned(),
                r#"{"filter":"nord"}"#.to_owned(),
            ],
        }
    );

    let picker_bg = parse_picker_args(&s(&[
        "--socket",
        "/tmp/b.sock",
        "background",
        "--theme",
        "gruvbox",
    ]))
    .expect("picker background");
    assert_eq!(picker_bg.socket, Some(PathBuf::from("/tmp/b.sock")));
    assert_eq!(
        picker_bg.request,
        Request::Dispatch {
            target: "shell".to_owned(),
            action: "open-modal".to_owned(),
            args: vec![
                "omarchy.background-picker".to_owned(),
                r#"{"theme":"gruvbox"}"#.to_owned(),
            ],
        }
    );

    let picker_bg_default = parse_picker_args(&s(&["background"])).expect("picker bg default");
    assert_eq!(picker_bg_default.socket, None);
    assert_eq!(
        picker_bg_default.request,
        Request::Dispatch {
            target: "shell".to_owned(),
            action: "open-modal".to_owned(),
            args: vec!["omarchy.background-picker".to_owned(), "{}".to_owned()],
        }
    );
    assert!(parse_picker_args(&s(&[])).is_err());
    assert!(parse_picker_args(&s(&["unknown"])).is_err());
    assert!(parse_picker_args(&s(&["theme", "--theme", "nord"])).is_err());
    assert!(parse_picker_args(&s(&["background", "--filter", "nord"])).is_err());

    // Extension directory discovery precedence: env > ../share/runeshell/extensions > ./extensions.
    let tmp = tempfile::tempdir().expect("tempdir");
    let env_dir = tmp.path().join("env-ext");
    let share_dir = tmp.path().join("usr/share/runeshell/extensions");
    let bin_path = tmp.path().join("usr/bin/runeshell");
    let cwd_ext = tmp.path().join("cwd/extensions");
    std::fs::create_dir_all(&env_dir).expect("mkdir env");
    std::fs::create_dir_all(&share_dir).expect("mkdir share");
    std::fs::create_dir_all(bin_path.parent().expect("bin parent")).expect("mkdir bin");
    std::fs::create_dir_all(&cwd_ext).expect("mkdir cwd");

    assert_eq!(
        discover_bundled_extensions_dir_with(
            Some(env_dir.to_str().expect("utf8")),
            Some(&bin_path),
            Some(&tmp.path().join("cwd")),
        ),
        Some(env_dir)
    );
    assert_eq!(
        discover_bundled_extensions_dir_with(None, Some(&bin_path), Some(&tmp.path().join("cwd")),),
        Some(
            bin_path
                .parent()
                .expect("p")
                .join("../share/runeshell/extensions")
        )
    );
    assert_eq!(
        discover_bundled_extensions_dir_with(None, None, Some(&tmp.path().join("cwd"))),
        Some(cwd_ext)
    );
}
