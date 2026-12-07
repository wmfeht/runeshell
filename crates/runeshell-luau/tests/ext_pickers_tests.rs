use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runeshell_luau::{
    Capability, ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostResult, ImageFit,
    ManifestSource, ModalChrome, ModalCtx, ModalKeyPolicy, ModalPlacement, NodeProps,
    ServiceDomain, SpringSpec, SurfaceEffectsRole, TimerSpec, UiCommand, ViewNode,
};
use serde_json::{Value, json};

fn extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions")
}

fn default_modal_ctx() -> ModalCtx {
    ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 1920,
        monitor_height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 12.0,
        reduce_motion: false,
        is_light: false,
        open_generation: 1,
        args: Value::Null,
    }
}

fn key_ev(key: &str) -> Value {
    json!({
        "key": key,
        "text": null,
        "shift": false,
        "ctrl": false,
        "alt": false,
        "super": false,
        "repeat": false,
    })
}

fn shift_key_ev(key: &str) -> Value {
    json!({
        "key": key,
        "text": null,
        "shift": true,
        "ctrl": false,
        "alt": false,
        "super": false,
        "repeat": false,
    })
}

fn text_key_ev(text: &str) -> Value {
    json!({
        "key": text,
        "text": text,
        "shift": false,
        "ctrl": false,
        "alt": false,
        "super": false,
        "repeat": false,
    })
}

fn sample_palette(bg: &str, accent: &str) -> Value {
    json!({
        "background": bg,
        "dark_background": "#101018",
        "darker_background": "#0a0a10",
        "lighter_background": "#2c2f42",
        "foreground": "#e6edf3",
        "accent": accent,
        "selection": "#333952",
        "muted": "#6c7394",
        "red": "#f7768e",
        "orange": "#ff9e64",
        "yellow": "#e0af68",
        "green": "#9ece6a",
        "cyan": "#7dcfff",
        "blue": "#7aa2f7",
        "magenta": "#bb9af7",
    })
}

fn make_theme(
    slug: &str,
    name: &str,
    is_active: bool,
    deletable: bool,
    preview_path: Option<&str>,
    thumbnail_path: Option<&str>,
) -> Value {
    json!({
        "slug": slug,
        "name": name,
        "dir": format!("/themes/{slug}"),
        "is_user": deletable,
        "is_stock": !deletable,
        "deletable": deletable,
        "is_active": is_active,
        "is_light": false,
        "preview_path": preview_path,
        "thumbnail_path": thumbnail_path,
        "background_count": 3,
        "palette": sample_palette("#1a1b26", "#7aa2f7"),
    })
}

fn make_bg(
    path: &str,
    filename: &str,
    theme_slug: &str,
    is_active: bool,
    is_video: bool,
    thumbnail_path: Option<&str>,
) -> Value {
    json!({
        "path": path,
        "filename": filename,
        "label": filename,
        "theme_slug": theme_slug,
        "is_user": false,
        "is_video": is_video,
        "is_active": is_active,
        "thumbnail_path": thumbnail_path,
        "width": 3840,
        "height": 2160,
        "file_size": 4_200_000,
    })
}

struct PickerMockState {
    themes: Vec<Value>,
    backgrounds: Vec<Value>,
    ui_commands: Vec<(String, UiCommand)>,
    service_calls: Vec<(String, ServiceDomain, String, Value)>,
    scheduled_timers: Vec<(String, String, TimerSpec)>,
    cancelled_timers: Vec<(String, String)>,
    next_timer_id: u64,
}

struct PickerMockHost {
    state: Mutex<PickerMockState>,
}

impl PickerMockHost {
    fn new(themes: Vec<Value>, backgrounds: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PickerMockState {
                themes,
                backgrounds,
                ui_commands: Vec::new(),
                service_calls: Vec::new(),
                scheduled_timers: Vec::new(),
                cancelled_timers: Vec::new(),
                next_timer_id: 1,
            }),
        })
    }

    fn ui_commands(&self) -> Vec<(String, UiCommand)> {
        self.state
            .lock()
            .expect("lock mock state")
            .ui_commands
            .clone()
    }

    fn service_calls(&self) -> Vec<(String, ServiceDomain, String, Value)> {
        self.state
            .lock()
            .expect("lock mock state")
            .service_calls
            .clone()
    }

    fn scheduled_timers(&self) -> Vec<(String, String, TimerSpec)> {
        self.state
            .lock()
            .expect("lock mock state")
            .scheduled_timers
            .clone()
    }

    fn cancelled_timers(&self) -> Vec<(String, String)> {
        self.state
            .lock()
            .expect("lock mock state")
            .cancelled_timers
            .clone()
    }

    fn clear_records(&self) {
        let mut s = self.state.lock().expect("lock mock state");
        s.ui_commands.clear();
        s.service_calls.clear();
        s.scheduled_timers.clear();
        s.cancelled_timers.clear();
    }

    fn set_backgrounds(&self, backgrounds: Vec<Value>) {
        self.state.lock().expect("lock mock state").backgrounds = backgrounds;
    }
}

impl HostBridge for PickerMockHost {
    fn theme_tokens(&self) -> HostResult<Value> {
        Ok(json!({
            "accent": "#7aa2f7",
            "bg": "#1a1b26",
            "fg": "#c0caf5",
        }))
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.state
            .lock()
            .expect("lock mock state")
            .ui_commands
            .push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.state.lock().expect("lock mock state");
        s.service_calls
            .push((ext_id.to_owned(), domain, method.to_owned(), params.clone()));
        match (domain, method) {
            (ServiceDomain::Theme, "list") => Ok(Value::Array(s.themes.clone())),
            (ServiceDomain::Theme, "backgrounds") => Ok(Value::Array(s.backgrounds.clone())),
            (ServiceDomain::Theme, "remove") => {
                if let Some(slug) = params.as_str() {
                    s.themes.retain(|t| t["slug"].as_str() != Some(slug));
                }
                Ok(json!({ "ok": true }))
            }
            (ServiceDomain::Theme, _) => Ok(json!({ "ok": true })),
            _ => Ok(json!(true)),
        }
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self.state.lock().expect("lock mock state");
        let id = format!("timer-{}", s.next_timer_id);
        s.next_timer_id += 1;
        s.scheduled_timers
            .push((ext_id.to_owned(), id.clone(), spec));
        Ok(id)
    }

    fn timer_cancel(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        let mut s = self.state.lock().expect("lock mock state");
        s.cancelled_timers
            .push((ext_id.to_owned(), timer_id.to_owned()));
        Ok(true)
    }
}

fn walk_nodes<'a>(node: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
    out.push(node);
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for child in children {
                walk_nodes(child, out);
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(t) = trailing {
                walk_nodes(t, out);
            }
        }
        _ => {}
    }
}

fn node_props(node: &ViewNode) -> &NodeProps {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props,
    }
}

fn find_by_key<'a>(root: &'a ViewNode, key: &str) -> Option<&'a ViewNode> {
    let mut nodes = Vec::new();
    walk_nodes(root, &mut nodes);
    nodes
        .into_iter()
        .find(|n| node_props(n).events.key.as_deref() == Some(key))
}

fn all_texts(root: &ViewNode) -> Vec<String> {
    let mut nodes = Vec::new();
    walk_nodes(root, &mut nodes);
    nodes
        .into_iter()
        .filter_map(|n| match n {
            ViewNode::Text { text, .. } => Some(text.clone()),
            ViewNode::Button { label, .. } => Some(label.clone()),
            _ => None,
        })
        .collect()
}

fn all_keys(root: &ViewNode) -> Vec<String> {
    let mut nodes = Vec::new();
    walk_nodes(root, &mut nodes);
    nodes
        .into_iter()
        .filter_map(|n| node_props(n).events.key.clone())
        .collect()
}

fn load_both_pickers(host: Arc<PickerMockHost>) -> ExtensionManager {
    let mut mgr = ExtensionManager::new(host);
    mgr.load_extension_dir(
        &extensions_dir().join("omarchy.theme-picker"),
        ManifestSource::Bundled,
    )
    .expect("load omarchy.theme-picker");
    mgr.load_extension_dir(
        &extensions_dir().join("omarchy.background-picker"),
        ManifestSource::Bundled,
    )
    .expect("load omarchy.background-picker");
    mgr
}

fn default_themes() -> Vec<Value> {
    vec![
        make_theme(
            "catppuccin",
            "Catppuccin",
            false,
            false,
            Some("/themes/catppuccin/preview.jpg"),
            None,
        ),
        make_theme(
            "everforest",
            "Everforest",
            false,
            false,
            Some("/themes/everforest/preview.jpg"),
            Some("/cache/everforest.jpg"),
        ),
        make_theme(
            "gruvbox",
            "Gruvbox",
            true,
            false,
            Some("/themes/gruvbox/preview.jpg"),
            None,
        ),
        make_theme(
            "nord",
            "Nord",
            false,
            false,
            Some("/themes/nord/preview.jpg"),
            None,
        ),
        make_theme(
            "tokyo-night",
            "Tokyo Night",
            false,
            false,
            Some("/themes/tokyo-night/preview.jpg"),
            None,
        ),
        make_theme("custom-minimal", "Custom Minimal", false, true, None, None),
    ]
}

fn default_backgrounds() -> Vec<Value> {
    vec![
        make_bg(
            "/wallpapers/01-forest.jpg",
            "01-forest.jpg",
            "gruvbox",
            false,
            false,
            None,
        ),
        make_bg(
            "/wallpapers/02-mountain.png",
            "02-mountain.png",
            "gruvbox",
            true,
            false,
            Some("/cache/02-mountain.jpg"),
        ),
        make_bg(
            "/wallpapers/03-aurora.mp4",
            "03-aurora.mp4",
            "gruvbox",
            false,
            true,
            Some("/cache/03-aurora.jpg"),
        ),
        make_bg(
            "/wallpapers/04-desert.webp",
            "04-desert.webp",
            "gruvbox",
            false,
            false,
            None,
        ),
    ]
}

#[test]
fn both_pickers_load_with_modal_manifests_and_command_aliases() {
    let host = PickerMockHost::new(default_themes(), default_backgrounds());
    let mgr = load_both_pickers(host);

    assert_eq!(
        mgr.extension_status("omarchy.theme-picker"),
        Some(&ExtensionStatus::Active)
    );
    assert_eq!(
        mgr.extension_status("omarchy.background-picker"),
        Some(&ExtensionStatus::Active)
    );

    assert_eq!(
        mgr.resolve_modal_id("picker.theme").as_deref(),
        Some("omarchy.theme-picker")
    );
    assert_eq!(
        mgr.resolve_modal_id("theme-picker").as_deref(),
        Some("omarchy.theme-picker")
    );
    assert_eq!(
        mgr.resolve_modal_id("picker.background").as_deref(),
        Some("omarchy.background-picker")
    );
    assert_eq!(
        mgr.resolve_modal_id("background-picker").as_deref(),
        Some("omarchy.background-picker")
    );

    for ext_id in ["omarchy.theme-picker", "omarchy.background-picker"] {
        let summary = mgr
            .list_extensions()
            .into_iter()
            .find(|s| s.id == ext_id)
            .expect("extension summary");
        assert!(summary.manifest.has_kind(ExtensionKind::Modal));
        assert!(summary.manifest.has_capability(Capability::Theme));
        assert!(summary.manifest.has_capability(Capability::Ui));
        let spec = mgr.modal_spec(ext_id).expect("modal spec");
        assert_eq!(spec.placement, ModalPlacement::Center);
        assert_eq!(spec.keys, ModalKeyPolicy::Exclusive);
        assert!(spec.backdrop_dim);
        assert!(spec.dismiss_on_outside_click);
        assert!(!spec.dismiss_on_escape);
        assert_eq!(spec.chrome, ModalChrome::Frameless);
        assert!(spec.preload_on_start);
    }
}

#[test]
fn theme_picker_prefetch_ordering_carousel_transforms_and_minimal_chrome() {
    let host = PickerMockHost::new(default_themes(), default_backgrounds());
    let mut mgr = load_both_pickers(host.clone());
    let ctx = default_modal_ctx();

    host.clear_records();
    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx)
        .expect("open theme picker");

    // Active theme is index 3 ("gruvbox"), so prefetch order must be:
    // [gruvbox (3), nord (4), everforest (2), tokyo-night (5), catppuccin (1)]
    // (index 6 "custom-minimal" has no preview_path and is skipped)
    let prefetch_call = host
        .service_calls()
        .into_iter()
        .find(|(_, domain, method, _)| {
            *domain == ServiceDomain::Theme && method == "prefetch_thumbnails"
        })
        .expect("prefetch_thumbnails call on open");
    assert_eq!(
        prefetch_call.3,
        json!([
            [
                "/themes/gruvbox/preview.jpg",
                "/themes/nord/preview.jpg",
                "/themes/everforest/preview.jpg",
                "/themes/tokyo-night/preview.jpg",
                "/themes/catppuccin/preview.jpg",
            ],
            960
        ])
    );

    let tree = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render theme modal");

    // Minimal stock-Omarchy chrome: NO filter pill when filter=="", NO delete confirm,
    // NO bottom shortcut bar / header toolbar / segmented scope bar!
    assert!(find_by_key(&tree, "theme-filter-pill").is_none());
    assert!(find_by_key(&tree, "theme-delete-confirm").is_none());
    let texts = all_texts(&tree);
    for forbidden in [
        "Current Theme",
        "All Themes",
        "Space",
        "Enter",
        "Esc",
        "Preview",
        "Delete",
        "Navigate",
        "Filter",
    ] {
        assert!(
            !texts.iter().any(|t| t.contains(forbidden)),
            "unexpected extra chrome text `{forbidden}` in minimal theme picker: {texts:?}"
        );
    }

    // Verify stage clip_fade & handlers
    let stage = find_by_key(&tree, "theme-carousel-stage").expect("carousel stage");
    assert_eq!(
        node_props(stage).style.clip_fade,
        Some([96.0, 0.0, 96.0, 0.0])
    );
    assert!(node_props(stage).events.on_wheel.is_some());
    assert!(node_props(stage).events.on_drag.is_some());

    // Verify active hero card ("gruvbox") vs neighbor ("nord") transforms and surface_effects
    let hero = find_by_key(&tree, "theme-card:gruvbox").expect("hero card");
    let hs = &node_props(hero).style;
    assert_eq!(hs.translate_x, Some(0.0));
    assert_eq!(hs.translate_y, Some(0.0));
    assert_eq!(hs.scale, Some(1.0));
    assert_eq!(hs.opacity, Some(1.0));
    assert_eq!(hs.z_index, Some(100));
    assert_eq!(hs.surface_effects, Some(SurfaceEffectsRole::Card));
    assert!(hs.shadow.is_none());
    assert_eq!(
        hs.motion,
        Some(SpringSpec::Custom {
            duration: 0.34,
            bounce: 0.10,
        })
    );
    assert!(find_by_key(&tree, "theme-active-badge:gruvbox").is_some());
    let hero_scrim = find_by_key(&tree, "theme-card-scrim:gruvbox").expect("hero scrim");
    assert_eq!(node_props(hero_scrim).style.opacity, Some(0.0));

    let right_neighbor = find_by_key(&tree, "theme-card:nord").expect("right neighbor card");
    let ns = &node_props(right_neighbor).style;
    assert!(ns.translate_x.unwrap_or(0.0) > 0.0);
    assert_eq!(ns.translate_y, Some(10.0));
    assert_eq!(ns.scale, Some(0.84));
    assert_eq!(
        ns.opacity,
        Some(1.0),
        "flanking ±1 card must stay opaque so overlapping cards never bleed through"
    );
    assert_eq!(ns.z_index, Some(90));
    assert_eq!(ns.surface_effects, Some(SurfaceEffectsRole::None));
    assert!(ns.shadow.is_some());
    let neighbor_scrim = find_by_key(&tree, "theme-card-scrim:nord").expect("neighbor scrim");
    assert_eq!(node_props(neighbor_scrim).style.opacity, Some(0.28));

    // Matched dot rail
    let active_dot = find_by_key(&tree, "theme-dot-active").expect("active dot");
    assert_eq!(
        node_props(active_dot).style.matched_id.as_deref(),
        Some("theme-carousel-dot")
    );
    assert!(node_props(active_dot).style.matched_in_place);

    // Missing preview renders procedural palette poster fallback (no ViewNode::Image for custom-minimal)
    assert!(find_by_key(&tree, "theme-poster:custom-minimal").is_some());
    assert!(find_by_key(&tree, "theme-img:custom-minimal").is_none());

    // Existing thumbnail_path preferred over preview_path for everforest
    let ef_img = find_by_key(&tree, "theme-img:everforest").expect("everforest image");
    assert!(matches!(
        ef_img,
        ViewNode::Image {
            source,
            fit: ImageFit::Cover,
            decode_width: Some(_),
            decode_height: Some(_),
            ..
        } if source == "/cache/everforest.jpg"
    ));

    // theme.thumbnail_ready updates gruvbox image source in-place
    mgr.on_event(
        "theme.thumbnail_ready",
        json!({
            "source_path": "/themes/gruvbox/preview.jpg",
            "thumbnail_path": "/cache/gruvbox-thumb.jpg",
        }),
    );
    let tree_after_thumb = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render after thumb ready");
    let gb_img = find_by_key(&tree_after_thumb, "theme-img:gruvbox").expect("gruvbox image");
    assert!(matches!(
        gb_img,
        ViewNode::Image { source, .. } if source == "/cache/gruvbox-thumb.jpg"
    ));
}

#[test]
fn theme_picker_navigation_filter_utf8_backspace_apply_and_shift_enter() {
    let host = PickerMockHost::new(default_themes(), default_backgrounds());
    let mut mgr = load_both_pickers(host.clone());
    let ctx = default_modal_ctx();

    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx);

    // Starts on gruvbox (idx 3); ArrowRight -> nord (4), Tab -> tokyo-night (5),
    // Shift+Tab -> nord (4), ArrowLeft -> gruvbox (3), Home -> catppuccin (1), End -> custom-minimal (6)
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("ArrowRight")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Tab")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", shift_key_ev("Tab")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("ArrowLeft")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Home")));
    let tree_home = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render home");
    assert_eq!(
        node_props(find_by_key(&tree_home, "theme-card:catppuccin").expect("catppuccin"))
            .style
            .scale,
        Some(1.0)
    );

    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("End")));
    let tree_end = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render end");
    assert_eq!(
        node_props(find_by_key(&tree_end, "theme-card:custom-minimal").expect("custom-minimal"))
            .style
            .scale,
        Some(1.0)
    );

    // Type-to-filter with UTF-8 character and Backspace
    assert!(mgr.on_modal_key("omarchy.theme-picker", text_key_ev("t")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", text_key_ev("o")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", text_key_ev("k")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", text_key_ev("é")));
    let tree_no_match = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render filtered no match");
    assert!(find_by_key(&tree_no_match, "theme-filter-pill").is_some());
    assert!(find_by_key(&tree_no_match, "theme-empty-state").is_some());

    // Backspace pops multi-byte 'é' cleanly -> "tok" matches "Tokyo Night"
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Backspace")));
    let tree_tok = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render tok");
    assert!(find_by_key(&tree_tok, "theme-card:tokyo-night").is_some());
    assert!(find_by_key(&tree_tok, "theme-card:catppuccin").is_none());
    let filter_text = find_by_key(&tree_tok, "theme-filter-text").expect("filter text");
    assert!(matches!(filter_text, ViewNode::Text { text, .. } if text == "tok"));

    // Shift+Enter applies WITHOUT closing modal
    host.clear_records();
    assert!(mgr.on_modal_key("omarchy.theme-picker", shift_key_ev("Enter")));
    assert!(host.service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme && m == "apply" && p == &json!("tokyo-night")
    }));
    assert!(
        host.ui_commands().is_empty(),
        "Shift+Enter must keep modal open"
    );

    // First Escape clears filter WITHOUT closing modal
    host.clear_records();
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Escape")));
    assert!(
        host.ui_commands().is_empty(),
        "first Escape must only clear filter"
    );
    let tree_cleared = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render after clearing filter");
    assert!(find_by_key(&tree_cleared, "theme-filter-pill").is_none());

    // Plain Enter applies AND closes modal
    host.clear_records();
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Enter")));
    assert!(host.service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme && m == "apply" && p == &json!("tokyo-night")
    }));
    assert_eq!(
        host.ui_commands(),
        vec![(
            "omarchy.theme-picker".to_owned(),
            UiCommand::CloseModal {
                modal_id: Some("omarchy.theme-picker".to_owned()),
                reason: Some("apply".to_owned()),
            },
        )]
    );

    // Re-open with initial filter arg + test pointer wheel, drag, click-neighbor, click-hero
    mgr.on_modal_open("omarchy.theme-picker", json!({ "filter": "ever" }), &ctx);
    let tree_arg_filter = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render with initial filter");
    assert!(find_by_key(&tree_arg_filter, "theme-filter-pill").is_some());
    assert!(find_by_key(&tree_arg_filter, "theme-card:everforest").is_some());
    assert!(find_by_key(&tree_arg_filter, "theme-card:nord").is_none());

    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx);
    // Wheel +1 steps gruvbox (3) -> nord (4)
    mgr.on_action(
        "omarchy.theme-picker",
        "carousel_wheel",
        json!({ "step_y": 1 }),
    )
    .expect("theme wheel next");
    let tree_wheel = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render theme after wheel");
    assert_eq!(
        node_props(find_by_key(&tree_wheel, "theme-card:nord").expect("nord"))
            .style
            .scale,
        Some(1.0)
    );

    // Drag right (+260) steps back to everforest (2)
    mgr.on_action(
        "omarchy.theme-picker",
        "carousel_drag",
        json!({ "phase": "down", "dx": 0 }),
    )
    .expect("theme drag down");
    mgr.on_action(
        "omarchy.theme-picker",
        "carousel_drag",
        json!({ "phase": "move", "dx": 260 }),
    )
    .expect("theme drag move");
    mgr.on_action(
        "omarchy.theme-picker",
        "carousel_drag",
        json!({ "phase": "up", "dx": 260 }),
    )
    .expect("theme drag up");
    let tree_drag = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render theme after drag");
    assert_eq!(
        node_props(find_by_key(&tree_drag, "theme-card:everforest").expect("everforest"))
            .style
            .scale,
        Some(1.0)
    );

    // Click neighbor centers without applying; clicking active hero applies & closes
    host.clear_records();
    mgr.on_action(
        "omarchy.theme-picker",
        "select_card",
        json!({ "index": 1, "slug": "catppuccin" }),
    )
    .expect("click neighbor theme");
    assert!(!host.service_calls().iter().any(|(_, _, m, _)| m == "apply"));
    mgr.on_action(
        "omarchy.theme-picker",
        "select_card",
        json!({ "index": 1, "slug": "catppuccin" }),
    )
    .expect("click active theme");
    assert!(host.service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme && m == "apply" && p == &json!("catppuccin")
    }));
    assert_eq!(
        host.ui_commands(),
        vec![(
            "omarchy.theme-picker".to_owned(),
            UiCommand::CloseModal {
                modal_id: Some("omarchy.theme-picker".to_owned()),
                reason: Some("apply".to_owned()),
            },
        )]
    );
}

#[test]
fn theme_picker_space_live_preview_and_escape_or_close_reverts() {
    let host = PickerMockHost::new(default_themes(), default_backgrounds());
    let mut mgr = load_both_pickers(host.clone());
    let ctx = default_modal_ctx();

    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx);
    host.clear_records();

    // Space previews selected theme ("gruvbox")
    assert!(mgr.on_modal_key(
        "omarchy.theme-picker",
        json!({
            "key": "Space",
            "text": " ",
            "shift": false,
            "ctrl": false,
            "alt": false,
            "super": false,
            "repeat": false,
        })
    ));
    assert!(host.service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme && m == "preview_colors" && p == &json!("gruvbox")
    }));

    // Escape reverts preview_colors(null) and closes modal
    host.clear_records();
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Escape")));
    assert!(host.service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme && m == "preview_colors" && p.is_null()
    }));
    assert_eq!(
        host.ui_commands(),
        vec![(
            "omarchy.theme-picker".to_owned(),
            UiCommand::CloseModal {
                modal_id: Some("omarchy.theme-picker".to_owned()),
                reason: Some("escape".to_owned()),
            },
        )]
    );

    // Re-open, toggle preview ON, then dismiss via outside-click (on_modal_close) -> must revert
    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx);
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Space")));
    host.clear_records();
    mgr.on_modal_close("omarchy.theme-picker", "outside-click");
    assert!(host.service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme && m == "preview_colors" && p.is_null()
    }));
}

#[test]
fn theme_picker_delete_only_for_deletable_user_themes_with_confirmation() {
    let host = PickerMockHost::new(default_themes(), default_backgrounds());
    let mut mgr = load_both_pickers(host.clone());
    let ctx = default_modal_ctx();

    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx);

    // Stock theme "gruvbox" has deletable=false -> Delete must NOT open confirm dialog
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Delete")));
    let tree_stock = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render stock");
    assert!(find_by_key(&tree_stock, "theme-delete-confirm").is_none());

    // Jump to End ("custom-minimal", deletable=true) -> Delete opens confirm dialog
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("End")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Delete")));
    let tree_confirm = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render confirm");
    assert!(find_by_key(&tree_confirm, "theme-delete-confirm").is_some());
    assert!(matches!(
        find_by_key(&tree_confirm, "theme-delete-title"),
        Some(ViewNode::Text { text, .. }) if text == "Remove \"Custom Minimal\"?"
    ));

    // Escape dismisses confirm without deleting
    host.clear_records();
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Escape")));
    assert!(
        !host
            .service_calls()
            .iter()
            .any(|(_, _, m, _)| m == "remove")
    );
    let tree_cancelled = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render cancelled");
    assert!(find_by_key(&tree_cancelled, "theme-delete-confirm").is_none());

    // Open confirm again, Right selects "Delete", Enter confirms -> calls remove("custom-minimal")
    host.clear_records();
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Delete")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("ArrowRight")));
    assert!(mgr.on_modal_key("omarchy.theme-picker", key_ev("Enter")));
    assert!(host.service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme && m == "remove" && p == &json!("custom-minimal")
    }));
    let tree_after_del = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render after delete");
    assert!(find_by_key(&tree_after_del, "theme-delete-confirm").is_none());
    assert!(find_by_key(&tree_after_del, "theme-card:custom-minimal").is_none());
}

#[test]
fn theme_picker_windowing_many_themes_reduce_motion_and_square_corners() {
    let themes: Vec<Value> = (1..=22)
        .map(|i| {
            make_theme(
                &format!("theme-{i:02}"),
                &format!("Theme {i:02}"),
                i == 11,
                false,
                Some(&format!("/themes/t{i:02}/preview.jpg")),
                None,
            )
        })
        .collect();
    let host = PickerMockHost::new(themes, default_backgrounds());
    let mut mgr = load_both_pickers(host);

    let mut ctx = default_modal_ctx();
    ctx.reduce_motion = true;
    ctx.corner_radius = 0.0;

    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx);
    let tree = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render many themes");

    // Visible cards strictly clamped to selected ± 4 => 9 unique cards
    let keys = all_keys(&tree);
    let card_keys: Vec<_> = keys
        .iter()
        .filter(|k| k.starts_with("theme-card:"))
        .collect();
    assert_eq!(card_keys.len(), 9);
    let unique_cards: HashSet<_> = card_keys.iter().collect();
    assert_eq!(unique_cards.len(), 9);

    // Dot rail capped at 15 dots (1 active + 14 inactive)
    let dot_count = keys
        .iter()
        .filter(|k| *k == "theme-dot-active" || k.starts_with("theme-dot:"))
        .count();
    assert_eq!(dot_count, 15);

    // reduce_motion=true -> motion="none" & transition=None; corner_radius=0 -> radius=0
    let hero = find_by_key(&tree, "theme-card:theme-11").expect("hero card");
    assert_eq!(
        node_props(hero).style.motion,
        Some(SpringSpec::Preset("none".to_owned()))
    );
    assert!(node_props(hero).style.transition.is_none());
    assert_eq!(node_props(hero).style.radius, Some(0.0));
}

#[test]
fn background_picker_widescreen_carousel_minimal_chrome_and_actions() {
    let host = PickerMockHost::new(default_themes(), default_backgrounds());
    let mut mgr = load_both_pickers(host.clone());
    let ctx = default_modal_ctx();

    host.clear_records();
    mgr.on_modal_open(
        "omarchy.background-picker",
        json!({ "theme": "gruvbox" }),
        &ctx,
    )
    .expect("open background picker");

    // Verify theme arg forwarded & prefetch ordered [active(2), 3, 1, 4]
    let calls = host.service_calls();
    assert!(calls.iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme && m == "backgrounds" && p == &json!({ "theme": "gruvbox" })
    }));
    let prefetch = calls
        .iter()
        .find(|(_, d, m, _)| *d == ServiceDomain::Theme && m == "prefetch_thumbnails")
        .expect("background prefetch");
    assert_eq!(
        prefetch.3,
        json!([
            [
                "/wallpapers/02-mountain.png",
                "/wallpapers/03-aurora.mp4",
                "/wallpapers/01-forest.jpg",
                "/wallpapers/04-desert.webp",
            ],
            960
        ])
    );

    let tree = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render background modal");

    // Hero dimensions: mon_w=1920 => clamp(floor(768), 440, 660)=660, hero_h=floor(660*9/16)=371
    let hero = find_by_key(&tree, "bg-card:/wallpapers/02-mountain.png").expect("hero bg card");
    assert_eq!(node_props(hero).style.width, Some(660.0));
    assert_eq!(node_props(hero).style.height, Some(371.0));
    assert_eq!(
        node_props(hero).style.surface_effects,
        Some(SurfaceEffectsRole::Card)
    );
    assert!(find_by_key(&tree, "bg-active-badge:/wallpapers/02-mountain.png").is_some());
    assert!(find_by_key(&tree, "bg-video-badge:/wallpapers/03-aurora.mp4").is_some());

    // ZERO header toolbar, ZERO caption bar, ZERO filename/resolution/filesize/shortcut text!
    let texts = all_texts(&tree);
    assert!(
        texts.iter().all(|t| t == "✓" || t == "▶"),
        "background picker must have zero header/caption/shortcut text, got: {texts:?}"
    );

    let dot = find_by_key(&tree, "bg-dot-active").expect("bg active dot");
    assert_eq!(
        node_props(dot).style.matched_id.as_deref(),
        Some("bg-carousel-dot")
    );
    assert!(node_props(dot).style.matched_in_place);

    // Click neighbor card (index 3) centers it WITHOUT applying yet
    host.clear_records();
    mgr.on_action(
        "omarchy.background-picker",
        "select_card",
        json!({ "index": 3, "path": "/wallpapers/03-aurora.mp4" }),
    )
    .expect("click neighbor card");
    assert!(
        !host
            .service_calls()
            .iter()
            .any(|(_, _, m, _)| m == "set_background")
    );
    let tree_centered = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render after click neighbor");
    assert_eq!(
        node_props(
            find_by_key(&tree_centered, "bg-card:/wallpapers/03-aurora.mp4").expect("aurora card")
        )
        .style
        .scale,
        Some(1.0)
    );

    // Shift+Enter applies while staying open
    host.clear_records();
    assert!(mgr.on_modal_key("omarchy.background-picker", shift_key_ev("Enter")));
    assert!(host.service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme
            && m == "set_background"
            && p == &json!("/wallpapers/03-aurora.mp4")
    }));
    assert!(host.ui_commands().is_empty());

    // Clicking active hero card applies AND closes
    host.clear_records();
    mgr.on_action(
        "omarchy.background-picker",
        "select_card",
        json!({ "index": 3, "path": "/wallpapers/03-aurora.mp4" }),
    )
    .expect("click active hero card");
    assert!(host.service_calls().iter().any(|(_, d, m, p)| {
        *d == ServiceDomain::Theme
            && m == "set_background"
            && p == &json!("/wallpapers/03-aurora.mp4")
    }));
    assert_eq!(
        host.ui_commands(),
        vec![(
            "omarchy.background-picker".to_owned(),
            UiCommand::CloseModal {
                modal_id: Some("omarchy.background-picker".to_owned()),
                reason: Some("apply".to_owned()),
            },
        )]
    );

    // Wheel and drag-to-scrub step cleanly
    mgr.on_action(
        "omarchy.background-picker",
        "carousel_wheel",
        json!({ "step_y": -1 }),
    )
    .expect("wheel step");
    let tree_wheel = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render after wheel");
    assert_eq!(
        node_props(
            find_by_key(&tree_wheel, "bg-card:/wallpapers/02-mountain.png").expect("mountain card")
        )
        .style
        .scale,
        Some(1.0)
    );

    mgr.on_action(
        "omarchy.background-picker",
        "carousel_drag",
        json!({ "phase": "down", "dx": 0 }),
    )
    .expect("drag down");
    mgr.on_action(
        "omarchy.background-picker",
        "carousel_drag",
        json!({ "phase": "move", "dx": -320 }),
    )
    .expect("drag move");
    mgr.on_action(
        "omarchy.background-picker",
        "carousel_drag",
        json!({ "phase": "up", "dx": -320 }),
    )
    .expect("drag up");
    let tree_drag = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render after drag");
    assert_eq!(
        node_props(
            find_by_key(&tree_drag, "bg-card:/wallpapers/04-desert.webp").expect("desert card")
        )
        .style
        .scale,
        Some(1.0)
    );

    // Keyboard navigation (Home, End, ArrowLeft, Tab, Shift+Tab, Escape) + thumbnail_ready update
    assert!(mgr.on_modal_key("omarchy.background-picker", key_ev("Home")));
    assert!(mgr.on_modal_key("omarchy.background-picker", key_ev("Tab")));
    assert!(mgr.on_modal_key("omarchy.background-picker", shift_key_ev("Tab")));
    let tree_home = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render bg home");
    assert_eq!(
        node_props(
            find_by_key(&tree_home, "bg-card:/wallpapers/01-forest.jpg").expect("forest card")
        )
        .style
        .scale,
        Some(1.0)
    );

    mgr.on_event(
        "theme.thumbnail_ready",
        json!({
            "source_path": "/wallpapers/01-forest.jpg",
            "thumbnail_path": "/cache/01-forest-thumb.jpg",
        }),
    );
    let tree_thumb = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render bg after thumb");
    assert!(matches!(
        find_by_key(&tree_thumb, "bg-img:/wallpapers/01-forest.jpg"),
        Some(ViewNode::Image { source, .. }) if source == "/cache/01-forest-thumb.jpg"
    ));

    host.clear_records();
    assert!(mgr.on_modal_key("omarchy.background-picker", key_ev("Escape")));
    assert_eq!(
        host.ui_commands(),
        vec![(
            "omarchy.background-picker".to_owned(),
            UiCommand::CloseModal {
                modal_id: Some("omarchy.background-picker".to_owned()),
                reason: Some("escape".to_owned()),
            },
        )]
    );
}

#[test]
fn background_picker_empty_state_renders_cleanly_and_closes() {
    let host = PickerMockHost::new(default_themes(), Vec::new());
    let mut mgr = load_both_pickers(host.clone());
    let ctx = default_modal_ctx();

    mgr.on_modal_open("omarchy.background-picker", json!({}), &ctx);
    let tree = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render empty background modal");

    assert!(find_by_key(&tree, "bg-empty-state").is_some());
    assert!(matches!(
        find_by_key(&tree, "bg-empty-label"),
        Some(ViewNode::Text { text, .. }) if text == "No backgrounds found"
    ));

    host.clear_records();
    mgr.on_action("omarchy.background-picker", "close_picker", Value::Null)
        .expect("close empty picker");
    assert_eq!(
        host.ui_commands(),
        vec![(
            "omarchy.background-picker".to_owned(),
            UiCommand::CloseModal {
                modal_id: Some("omarchy.background-picker".to_owned()),
                reason: Some("escape".to_owned()),
            },
        )]
    );

    // Now add backgrounds and fire background.changed -> carousel appears cleanly
    host.set_backgrounds(default_backgrounds());
    mgr.on_event("background.changed", json!({}));
    let tree_populated = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render populated");
    assert!(find_by_key(&tree_populated, "bg-empty-state").is_none());
    assert!(find_by_key(&tree_populated, "bg-carousel-stage").is_some());
}

#[test]
fn theme_picker_non_ascii_previewless_monogram_renders_valid_utf8_without_error() {
    let themes = vec![
        make_theme("ete", "Été", true, true, None, None),
        make_theme("sakura-theme", "桜 Theme", false, true, None, None),
        make_theme("ocean-wave", "🌊 Ocean", false, true, None, None),
    ];
    let host = PickerMockHost::new(themes, Vec::new());
    let mut mgr = load_both_pickers(host);
    let ctx = default_modal_ctx();

    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx)
        .expect("open theme picker with non-ASCII preview-less themes");

    let tree = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render non-ASCII posters cleanly without lowering error");
    assert_eq!(
        mgr.extension_status("omarchy.theme-picker"),
        Some(&ExtensionStatus::Active)
    );
    assert!(
        !matches!(tree, ViewNode::BarIconButton { .. }),
        "must not fall back to an error badge"
    );

    for (slug, expected_monogram) in [("ete", "É"), ("sakura-theme", "桜T"), ("ocean-wave", "🌊O")]
    {
        let mono_box = find_by_key(&tree, &format!("theme-poster-monogram:{slug}"))
            .unwrap_or_else(|| panic!("missing poster monogram box for `{slug}`"));
        let mono_texts = all_texts(mono_box);
        assert_eq!(
            mono_texts,
            vec![expected_monogram.to_owned()],
            "unexpected UTF-8 monogram for `{slug}`"
        );
    }
}

#[test]
fn both_pickers_drag_cumulative_moves_and_cancelled_up_revert() {
    let host = PickerMockHost::new(default_themes(), default_backgrounds());
    let mut mgr = load_both_pickers(host.clone());
    let ctx = default_modal_ctx();

    // --- Theme Picker (hero_w=580 on 1920px => threshold = floor(580 * 0.22) = 127) ---
    // Starts on gruvbox (idx 3). Cumulative moves:
    //   dx = -50  -> offset = 0  -> idx 3 (gruvbox)
    //   dx = -110 -> offset = -1 -> idx 4 (nord)
    //   dx = -180 -> offset = -1 -> idx 4 (nord, NOT skipping to 5 or 6!)
    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx);
    let _ = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("initial theme render");

    mgr.on_action(
        "omarchy.theme-picker",
        "carousel_drag",
        json!({ "phase": "down", "dx": 0, "cancelled": false }),
    )
    .expect("theme drag down");
    for (dx, expected_slug) in [
        (-50, "gruvbox"),
        (-110, "nord"),
        (-180, "nord"),
        (-260, "tokyo-night"),
    ] {
        mgr.on_action(
            "omarchy.theme-picker",
            "carousel_drag",
            json!({ "phase": "move", "dx": dx, "cancelled": false }),
        )
        .expect("theme drag move");
        let tree = mgr
            .render_modal("omarchy.theme-picker", &ctx)
            .expect("render during theme drag");
        assert_eq!(
            node_props(
                find_by_key(&tree, &format!("theme-card:{expected_slug}"))
                    .unwrap_or_else(|| panic!("missing `{expected_slug}` at dx={dx}"))
            )
            .style
            .scale,
            Some(1.0),
            "expected `{expected_slug}` active at cumulative dx={dx}"
        );
    }

    // Cancelled drag up reverts back to pre-drag index 3 ("gruvbox") and updates prefetch
    host.clear_records();
    mgr.on_action(
        "omarchy.theme-picker",
        "carousel_drag",
        json!({ "phase": "up", "dx": -260, "cancelled": true }),
    )
    .expect("theme drag cancelled up");
    let tree_reverted = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render after theme drag cancel");
    assert_eq!(
        node_props(find_by_key(&tree_reverted, "theme-card:gruvbox").expect("gruvbox"))
            .style
            .scale,
        Some(1.0),
        "cancelled drag up must revert theme selection to gruvbox"
    );
    assert!(
        host.service_calls()
            .iter()
            .any(|(_, d, m, _)| { *d == ServiceDomain::Theme && m == "prefetch_thumbnails" }),
        "reverted drag must refresh prioritized prefetch window"
    );

    // --- Background Picker (hero_w=660 on 1920px => threshold = floor(660 * 0.22) = 145) ---
    // Starts on 02-mountain.png (idx 2). Cumulative moves:
    //   dx = -50  -> offset = 0  -> idx 2 (02-mountain.png)
    //   dx = -110 -> offset = -1 -> idx 3 (03-aurora.mp4)
    //   dx = -180 -> offset = -1 -> idx 3 (03-aurora.mp4, no overshoot!)
    mgr.on_modal_open("omarchy.background-picker", json!({}), &ctx);
    let _ = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("initial bg render");

    mgr.on_action(
        "omarchy.background-picker",
        "carousel_drag",
        json!({ "phase": "down", "dx": 0, "cancelled": false }),
    )
    .expect("bg drag down");
    for (dx, expected_path) in [
        (-50, "/wallpapers/02-mountain.png"),
        (-110, "/wallpapers/03-aurora.mp4"),
        (-180, "/wallpapers/03-aurora.mp4"),
        (-300, "/wallpapers/04-desert.webp"),
    ] {
        mgr.on_action(
            "omarchy.background-picker",
            "carousel_drag",
            json!({ "phase": "move", "dx": dx, "cancelled": false }),
        )
        .expect("bg drag move");
        let tree = mgr
            .render_modal("omarchy.background-picker", &ctx)
            .expect("render during bg drag");
        assert_eq!(
            node_props(
                find_by_key(&tree, &format!("bg-card:{expected_path}"))
                    .unwrap_or_else(|| panic!("missing `{expected_path}` at dx={dx}"))
            )
            .style
            .scale,
            Some(1.0),
            "expected `{expected_path}` active at cumulative dx={dx}"
        );
    }

    // Cancelled drag up reverts back to pre-drag index 2 ("02-mountain.png") and updates prefetch
    host.clear_records();
    mgr.on_action(
        "omarchy.background-picker",
        "carousel_drag",
        json!({ "phase": "up", "dx": -300, "cancelled": true }),
    )
    .expect("bg drag cancelled up");
    let bg_reverted = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render after bg drag cancel");
    assert_eq!(
        node_props(
            find_by_key(&bg_reverted, "bg-card:/wallpapers/02-mountain.png").expect("mountain")
        )
        .style
        .scale,
        Some(1.0),
        "cancelled drag up must revert background selection to 02-mountain.png"
    );
    assert!(
        host.service_calls()
            .iter()
            .any(|(_, d, m, _)| { *d == ServiceDomain::Theme && m == "prefetch_thumbnails" }),
        "reverted bg drag must refresh prioritized prefetch window"
    );
}

#[test]
fn pickers_flanking_decode_sizes_opaque_scrims_and_large_uncached_fallback() {
    // --- Background picker: 6 entries (active at index 1 so deltas 0..=4 are visible) ---
    let mut bgs = vec![
        make_bg(
            "/wp/01-hero.png",
            "01-hero.png",
            "gruvbox",
            true,
            false,
            Some("/cache/01-hero.jpg"),
        ),
        make_bg(
            "/wp/02-flank1.png",
            "02-flank1.png",
            "gruvbox",
            false,
            false,
            Some("/cache/02-flank1.jpg"),
        ),
        // Large (> 1 MiB) uncached wallpaper -> placeholder until thumbnail_ready!
        make_bg(
            "/wp/03-large-uncached.png",
            "03-large-uncached.png",
            "gruvbox",
            false,
            false,
            None,
        ),
        // Uncached video (even small file_size) -> placeholder until thumbnail_ready!
        json!({
            "path": "/wp/04-video-uncached.mp4",
            "filename": "04-video-uncached.mp4",
            "label": "04-video-uncached.mp4",
            "theme_slug": "gruvbox",
            "is_user": false,
            "is_video": true,
            "is_active": false,
            "thumbnail_path": null,
            "file_size": 500_000,
        }),
        // Small (<= 1 MiB) uncached image -> safe to render path directly!
        json!({
            "path": "/wp/05-small-uncached.png",
            "filename": "05-small-uncached.png",
            "label": "05-small-uncached.png",
            "theme_slug": "gruvbox",
            "is_user": false,
            "is_video": false,
            "is_active": false,
            "thumbnail_path": null,
            "file_size": 250_000,
        }),
    ];
    bgs.push(make_bg(
        "/wp/06-offscreen.png",
        "06-offscreen.png",
        "gruvbox",
        false,
        false,
        Some("/cache/06-offscreen.jpg"),
    ));

    // --- Theme picker: active hero + flanking + large uncached preview (> 1 MiB) + small preview ---
    let themes = vec![
        make_theme(
            "hero-theme",
            "Hero Theme",
            true,
            false,
            Some("/themes/hero/preview.png"),
            Some("/cache/hero.jpg"),
        ),
        make_theme(
            "flank-theme",
            "Flank Theme",
            false,
            false,
            Some("/themes/flank/preview.png"),
            Some("/cache/flank.jpg"),
        ),
        json!({
            "slug": "huge-uncached",
            "name": "Huge Uncached",
            "dir": "/themes/huge-uncached",
            "is_user": false,
            "is_stock": true,
            "deletable": false,
            "is_active": false,
            "is_light": false,
            "preview_path": "/themes/huge-uncached/preview-4k.png",
            "preview_file_size": 5_500_000,
            "thumbnail_path": null,
            "background_count": 2,
            "palette": sample_palette("#1a1b26", "#7aa2f7"),
        }),
        json!({
            "slug": "small-uncached",
            "name": "Small Uncached",
            "dir": "/themes/small-uncached",
            "is_user": false,
            "is_stock": true,
            "deletable": false,
            "is_active": false,
            "is_light": false,
            "preview_path": "/themes/small-uncached/preview-small.png",
            "preview_file_size": 200_000,
            "thumbnail_path": null,
            "background_count": 1,
            "palette": sample_palette("#1a1b26", "#7aa2f7"),
        }),
        make_theme(
            "outer-theme",
            "Outer Theme",
            false,
            false,
            Some("/themes/outer/preview.png"),
            Some("/cache/outer.jpg"),
        ),
    ];

    let host = PickerMockHost::new(themes, bgs);
    let mut mgr = load_both_pickers(host);
    let ctx = default_modal_ctx();

    // 1. Verify Background Picker flanking decode sizes, opaque ±1/±2 cards + scrims, and large fallback
    mgr.on_modal_open("omarchy.background-picker", json!({}), &ctx)
        .expect("open background picker");
    let bg_tree = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render background picker");

    fn must_find<'a>(root: &'a ViewNode, key: &str) -> &'a ViewNode {
        find_by_key(root, key).unwrap_or_else(|| panic!("missing expected node `{key}`"))
    }

    let hero_img = must_find(&bg_tree, "bg-img:/wp/01-hero.png");
    let flank_img = must_find(&bg_tree, "bg-img:/wp/02-flank1.png");
    let (hero_dw, hero_dh) = match hero_img {
        ViewNode::Image {
            decode_width,
            decode_height,
            ..
        } => (*decode_width, *decode_height),
        other => panic!("expected hero ViewNode::Image, got {other:?}"),
    };
    let (flank_dw, flank_dh) = match flank_img {
        ViewNode::Image {
            decode_width,
            decode_height,
            ..
        } => (*decode_width, *decode_height),
        other => panic!("expected flank ViewNode::Image, got {other:?}"),
    };
    assert_eq!((hero_dw, hero_dh), (Some(660.0), Some(371.0)));
    assert_eq!((flank_dw, flank_dh), (Some(363.0), Some(204.0)));
    assert!(flank_dw.expect("flank dw") < hero_dw.expect("hero dw"));

    // Opaque outer cards for delta 0, 1, 2; outer alpha fade only for |delta| >= 3
    assert_eq!(
        node_props(must_find(&bg_tree, "bg-card:/wp/01-hero.png"))
            .style
            .opacity,
        Some(1.0)
    );
    assert_eq!(
        node_props(must_find(&bg_tree, "bg-card:/wp/02-flank1.png"))
            .style
            .opacity,
        Some(1.0)
    );
    assert_eq!(
        node_props(must_find(&bg_tree, "bg-card:/wp/03-large-uncached.png"))
            .style
            .opacity,
        Some(1.0)
    );
    assert_eq!(
        node_props(must_find(&bg_tree, "bg-card:/wp/04-video-uncached.mp4"))
            .style
            .opacity,
        Some(0.45)
    );
    assert_eq!(
        node_props(must_find(&bg_tree, "bg-card:/wp/05-small-uncached.png"))
            .style
            .opacity,
        Some(0.25)
    );

    // Smooth inner scrim dims flanking cards without letting behind-cards bleed through
    assert_eq!(
        node_props(must_find(&bg_tree, "bg-card-scrim:/wp/01-hero.png"))
            .style
            .opacity,
        Some(0.0)
    );
    assert_eq!(
        node_props(must_find(&bg_tree, "bg-card-scrim:/wp/02-flank1.png"))
            .style
            .opacity,
        Some(0.28)
    );
    assert_eq!(
        node_props(must_find(
            &bg_tree,
            "bg-card-scrim:/wp/03-large-uncached.png"
        ))
        .style
        .opacity,
        Some(0.48)
    );
    assert_eq!(
        node_props(must_find(
            &bg_tree,
            "bg-card-scrim:/wp/04-video-uncached.mp4"
        ))
        .style
        .opacity,
        Some(0.62)
    );

    // Light mode uses slightly softer scrim opacities
    let mut light_ctx = ctx.clone();
    light_ctx.is_light = true;
    let bg_light = mgr
        .render_modal("omarchy.background-picker", &light_ctx)
        .expect("render light background picker");
    assert_eq!(
        node_props(must_find(&bg_light, "bg-card-scrim:/wp/02-flank1.png"))
            .style
            .opacity,
        Some(0.22)
    );
    assert_eq!(
        node_props(must_find(
            &bg_light,
            "bg-card-scrim:/wp/03-large-uncached.png"
        ))
        .style
        .opacity,
        Some(0.38)
    );
    assert_eq!(
        node_props(must_find(
            &bg_light,
            "bg-card-scrim:/wp/04-video-uncached.mp4"
        ))
        .style
        .opacity,
        Some(0.50)
    );

    // Large uncached image and uncached video render placeholders (NO raw 4K/video ViewNode::Image);
    // small uncached image renders directly
    assert!(find_by_key(&bg_tree, "bg-placeholder:/wp/03-large-uncached.png").is_some());
    assert!(find_by_key(&bg_tree, "bg-img:/wp/03-large-uncached.png").is_none());
    assert!(find_by_key(&bg_tree, "bg-placeholder:/wp/04-video-uncached.mp4").is_some());
    assert!(find_by_key(&bg_tree, "bg-img:/wp/04-video-uncached.mp4").is_none());
    assert!(matches!(
        find_by_key(&bg_tree, "bg-img:/wp/05-small-uncached.png"),
        Some(ViewNode::Image { source, .. }) if source == "/wp/05-small-uncached.png"
    ));

    // Once theme.thumbnail_ready arrives, large uncached wallpaper swaps cleanly to ViewNode::Image!
    mgr.on_event(
        "theme.thumbnail_ready",
        json!({
            "source_path": "/wp/03-large-uncached.png",
            "thumbnail_path": "/cache/03-large-thumb.jpg",
        }),
    );
    let bg_after_ready = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render after bg thumbnail_ready");
    assert!(find_by_key(&bg_after_ready, "bg-placeholder:/wp/03-large-uncached.png").is_none());
    assert!(matches!(
        find_by_key(&bg_after_ready, "bg-img:/wp/03-large-uncached.png"),
        Some(ViewNode::Image { source, .. }) if source == "/cache/03-large-thumb.jpg"
    ));

    // 2. Verify Theme Picker flanking decode sizes, opaque scrims, and large preview palette poster
    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx)
        .expect("open theme picker");
    let th_tree = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render theme picker");

    let th_hero_img = must_find(&th_tree, "theme-img:hero-theme");
    let th_flank_img = must_find(&th_tree, "theme-img:flank-theme");
    let th_hero_dw = match th_hero_img {
        ViewNode::Image { decode_width, .. } => decode_width.expect("hero decode_width"),
        other => panic!("expected theme hero image, got {other:?}"),
    };
    let th_flank_dw = match th_flank_img {
        ViewNode::Image { decode_width, .. } => decode_width.expect("flank decode_width"),
        other => panic!("expected theme flank image, got {other:?}"),
    };
    assert_eq!(th_hero_dw, 580.0);
    assert_eq!(th_flank_dw, 319.0);
    assert!(th_flank_dw < th_hero_dw);

    // Opaque outer cards for delta 0, 1, 2; outer alpha fade for |delta| >= 3
    assert_eq!(
        node_props(must_find(&th_tree, "theme-card:flank-theme"))
            .style
            .opacity,
        Some(1.0)
    );
    assert_eq!(
        node_props(must_find(&th_tree, "theme-card:huge-uncached"))
            .style
            .opacity,
        Some(1.0)
    );
    assert_eq!(
        node_props(must_find(&th_tree, "theme-card:small-uncached"))
            .style
            .opacity,
        Some(0.45)
    );
    assert_eq!(
        node_props(must_find(&th_tree, "theme-card:outer-theme"))
            .style
            .opacity,
        Some(0.25)
    );
    assert_eq!(
        node_props(must_find(&th_tree, "theme-card-scrim:hero-theme"))
            .style
            .opacity,
        Some(0.0)
    );
    assert_eq!(
        node_props(must_find(&th_tree, "theme-card-scrim:flank-theme"))
            .style
            .opacity,
        Some(0.28)
    );
    assert_eq!(
        node_props(must_find(&th_tree, "theme-card-scrim:huge-uncached"))
            .style
            .opacity,
        Some(0.48)
    );

    // Huge uncached theme preview (> 1 MiB) renders procedural palette poster until thumbnail_ready;
    // small uncached preview renders directly
    assert!(find_by_key(&th_tree, "theme-poster:huge-uncached").is_some());
    assert!(find_by_key(&th_tree, "theme-img:huge-uncached").is_none());
    assert!(matches!(
        find_by_key(&th_tree, "theme-img:small-uncached"),
        Some(ViewNode::Image { source, .. }) if source == "/themes/small-uncached/preview-small.png"
    ));

    mgr.on_event(
        "theme.thumbnail_ready",
        json!({
            "source_path": "/themes/huge-uncached/preview-4k.png",
            "thumbnail_path": "/cache/huge-uncached-thumb.jpg",
        }),
    );
    let th_after_ready = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render theme picker after thumbnail_ready");
    assert!(find_by_key(&th_after_ready, "theme-poster:huge-uncached").is_none());
    assert!(matches!(
        find_by_key(&th_after_ready, "theme-img:huge-uncached"),
        Some(ViewNode::Image { source, .. }) if source == "/cache/huge-uncached-thumb.jpg"
    ));
}

#[test]
fn pickers_diffuse_backdrop_defaults_on_and_toggles_via_on_config_changed() {
    let host = PickerMockHost::new(default_themes(), default_backgrounds());
    let mut mgr = load_both_pickers(host);
    let ctx = default_modal_ctx();

    // Verify manifest schema exposes `diffuse_backdrop` defaulting to `true` for both pickers.
    for ext_id in ["omarchy.theme-picker", "omarchy.background-picker"] {
        let summary = mgr
            .list_extensions()
            .into_iter()
            .find(|s| s.id == ext_id)
            .expect("extension summary");
        assert_eq!(
            summary.manifest.defaults.get("diffuse_backdrop"),
            Some(&json!(true)),
            "{ext_id} must default diffuse_backdrop = true"
        );
        assert!(
            summary
                .manifest
                .settings_schema
                .iter()
                .any(|f| f.key == "diffuse_backdrop"),
            "{ext_id} must declare diffuse_backdrop in settings_schema"
        );
    }

    for (ext_id, backdrop_key, hero_card_key) in [
        (
            "omarchy.theme-picker",
            "theme-carousel-diffuse-backdrop",
            "theme-card:gruvbox",
        ),
        (
            "omarchy.background-picker",
            "bg-carousel-diffuse-backdrop",
            "bg-card:/wallpapers/02-mountain.png",
        ),
    ] {
        mgr.on_modal_open(ext_id, json!({}), &ctx)
            .expect("open picker");

        // Rendered by default (`diffuse_backdrop = true`) behind the stage at z_index = 1
        let tree_default = mgr.render_modal(ext_id, &ctx).expect("render default");
        let backdrop = find_by_key(&tree_default, backdrop_key)
            .unwrap_or_else(|| panic!("expected `{backdrop_key}` by default for {ext_id}"));
        let style = &node_props(backdrop).style;
        assert_eq!(style.z_index, Some(1));
        assert_eq!(
            style.bg, None,
            "{ext_id} diffuse backdrop must omit `bg` so Rune never cuts a sharp see-through shadow hole"
        );
        let dark_shadows = style
            .shadow
            .as_ref()
            .expect("diffuse backdrop must apply two-layer diffused shadow");
        assert_eq!(dark_shadows.len(), 2);
        assert_eq!(dark_shadows[0].color, "#00000078");

        // Backdrop caster box must stay strictly inside the active hero card footprint so no
        // ghost rectangle edge can protrude past the first, middle, or last card.
        let hero_card = find_by_key(&tree_default, hero_card_key)
            .unwrap_or_else(|| panic!("expected active hero `{hero_card_key}` for {ext_id}"));
        let hero_style = &node_props(hero_card).style;
        let (bx, by, bw, bh) = (
            style.x.expect("backdrop x"),
            style.y.expect("backdrop y"),
            style.width.expect("backdrop width"),
            style.height.expect("backdrop height"),
        );
        let (hx, hy, hw, hh) = (
            hero_style.x.expect("hero x"),
            hero_style.y.expect("hero y"),
            hero_style.width.expect("hero width"),
            hero_style.height.expect("hero height"),
        );
        assert!(
            bx >= hx && bx + bw <= hx + hw && by >= hy && by + bh <= hy + hh,
            "{ext_id} diffuse backdrop ({bx},{by},{bw}x{bh}) must stay strictly inside hero card ({hx},{hy},{hw}x{hh})"
        );

        // Light mode switches to subtler light shadow palette while keeping `bg = None`
        let mut light_ctx = ctx.clone();
        light_ctx.is_light = true;
        let tree_light = mgr.render_modal(ext_id, &light_ctx).expect("render light");
        let light_backdrop =
            find_by_key(&tree_light, backdrop_key).expect("light diffuse backdrop");
        let light_style = &node_props(light_backdrop).style;
        assert_eq!(light_style.bg, None);
        let light_shadows = light_style
            .shadow
            .as_ref()
            .expect("light diffuse backdrop shadows");
        assert_eq!(light_shadows.len(), 2);
        assert_eq!(light_shadows[0].color, "#00000034");

        // Disabling via on_config_changed omits the diffuse backdrop node completely
        mgr.on_config_changed(ext_id, json!({ "diffuse_backdrop": false }))
            .expect("disable diffuse_backdrop");
        let tree_disabled = mgr.render_modal(ext_id, &ctx).expect("render disabled");
        assert!(
            find_by_key(&tree_disabled, backdrop_key).is_none(),
            "{ext_id} must omit `{backdrop_key}` when diffuse_backdrop = false"
        );

        // Re-enabling restores it cleanly
        mgr.on_config_changed(ext_id, json!({ "diffuse_backdrop": true }))
            .expect("re-enable diffuse_backdrop");
        let tree_reenabled = mgr.render_modal(ext_id, &ctx).expect("render re-enabled");
        assert!(find_by_key(&tree_reenabled, backdrop_key).is_some());
    }
}

#[test]
fn pickers_thumb_fallback_timer_coalesces_and_falls_back_non_video_entries_only() {
    let bgs = vec![
        make_bg(
            "/wp/large-a.exotic",
            "large-a.exotic",
            "gruvbox",
            true,
            false,
            None,
        ),
        make_bg(
            "/wp/video-b.mp4",
            "video-b.mp4",
            "gruvbox",
            false,
            true,
            None,
        ),
        make_bg(
            "/wp/large-c.exotic",
            "large-c.exotic",
            "gruvbox",
            false,
            false,
            None,
        ),
    ];
    let themes = vec![
        json!({
            "slug": "huge-theme",
            "name": "Huge Theme",
            "dir": "/themes/huge-theme",
            "is_user": false,
            "is_stock": true,
            "deletable": false,
            "is_active": true,
            "is_light": false,
            "preview_path": "/themes/huge-theme/preview.exotic",
            "preview_file_size": 4_500_000,
            "thumbnail_path": null,
            "background_count": 1,
            "palette": sample_palette("#1a1b26", "#7aa2f7"),
        }),
        make_theme(
            "cached-theme",
            "Cached Theme",
            false,
            false,
            Some("/themes/cached/preview.png"),
            Some("/cache/cached.jpg"),
        ),
    ];

    let host = PickerMockHost::new(themes, bgs);
    let mut mgr = load_both_pickers(host.clone());
    let ctx = default_modal_ctx();

    // --- Background Picker ---
    host.clear_records();
    mgr.on_modal_open("omarchy.background-picker", json!({}), &ctx)
        .expect("open background picker");
    assert_eq!(
        host.scheduled_timers(),
        vec![(
            "omarchy.background-picker".to_owned(),
            "timer-1".to_owned(),
            TimerSpec::AfterMs {
                delay_ms: 600,
                topic: "thumb_fallback".to_owned(),
            },
        )],
        "on_open with large uncached non-video wallpapers must schedule a single 600ms thumb_fallback timer"
    );

    // Stepping while the timer is still pending must coalesce (no duplicate timer scheduled).
    assert!(mgr.on_modal_key("omarchy.background-picker", key_ev("ArrowRight")));
    assert_eq!(
        host.scheduled_timers().len(),
        1,
        "subsequent prefetch_window calls must coalesce onto the single pending fallback timer"
    );

    // Before thumb_fallback fires, both large non-video and video entries stay on opaque placeholder.
    let bg_before = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render bg before fallback");
    let bg_card = find_by_key(&bg_before, "bg-card:/wp/large-a.exotic").expect("bg card");
    assert_eq!(
        node_props(bg_card).style.bg.as_deref(),
        Some("surface.opaque"),
        "background picker cards must use surface.opaque so transparency never causes bleed-through"
    );
    assert!(find_by_key(&bg_before, "bg-placeholder:/wp/large-a.exotic").is_some());
    assert!(find_by_key(&bg_before, "bg-img:/wp/large-a.exotic").is_none());
    assert!(find_by_key(&bg_before, "bg-placeholder:/wp/video-b.mp4").is_some());
    assert!(find_by_key(&bg_before, "bg-img:/wp/video-b.mp4").is_none());

    // When thumb_fallback fires (e.g. vipsthumbnail missing or skipped format), non-video entries
    // fall back to direct rendering via ScaledImagePool, while video entries remain on placeholder!
    mgr.on_event("thumb_fallback", json!({}));
    let bg_after = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render bg after fallback");
    assert!(find_by_key(&bg_after, "bg-placeholder:/wp/large-a.exotic").is_none());
    assert!(matches!(
        find_by_key(&bg_after, "bg-img:/wp/large-a.exotic"),
        Some(ViewNode::Image { source, .. }) if source == "/wp/large-a.exotic"
    ));
    assert!(matches!(
        find_by_key(&bg_after, "bg-img:/wp/large-c.exotic"),
        Some(ViewNode::Image { source, .. }) if source == "/wp/large-c.exotic"
    ));
    assert!(
        find_by_key(&bg_after, "bg-placeholder:/wp/video-b.mp4").is_some(),
        "uncached video entries must remain on placeholder even after thumb_fallback"
    );
    assert!(find_by_key(&bg_after, "bg-img:/wp/video-b.mp4").is_none());

    // Re-opening resets allow_direct_fallback and starts clean on placeholder again; closing cancels timer.
    host.clear_records();
    mgr.on_modal_open("omarchy.background-picker", json!({}), &ctx)
        .expect("reopen bg picker");
    let bg_reopened = mgr
        .render_modal("omarchy.background-picker", &ctx)
        .expect("render reopened bg picker");
    assert!(find_by_key(&bg_reopened, "bg-placeholder:/wp/large-a.exotic").is_some());
    assert!(find_by_key(&bg_reopened, "bg-img:/wp/large-a.exotic").is_none());
    mgr.on_modal_close("omarchy.background-picker", "escape");
    assert_eq!(host.cancelled_timers().len(), 1);

    // --- Theme Picker ---
    host.clear_records();
    mgr.on_modal_open("omarchy.theme-picker", json!({}), &ctx)
        .expect("open theme picker");
    assert_eq!(host.scheduled_timers().len(), 1);
    let th_before = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render theme before fallback");
    assert!(find_by_key(&th_before, "theme-poster:huge-theme").is_some());
    assert!(find_by_key(&th_before, "theme-img:huge-theme").is_none());

    mgr.on_event("thumb_fallback", json!({}));
    let th_after = mgr
        .render_modal("omarchy.theme-picker", &ctx)
        .expect("render theme after fallback");
    assert!(find_by_key(&th_after, "theme-poster:huge-theme").is_none());
    assert!(matches!(
        find_by_key(&th_after, "theme-img:huge-theme"),
        Some(ViewNode::Image { source, .. }) if source == "/themes/huge-theme/preview.exotic"
    ));
}
